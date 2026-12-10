//! Inactive profiles refresh their OAuth token only after the usage endpoint
//! refuses the stored one (port of upstream claude-swap 8042fe0, issue #596:
//! a refresh token is spent once it is sent, so it must not be sent on a
//! network that is already failing).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use claude_switch::claude_api::{
    ClaudeUsage, Endpoints, ModelWindow, UsageError, Window, usage_for_profile,
};
use serde_json::{Value, json};

// ── mock: usage answers by bearer token, calls are recorded in order ──

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    body: Value,
    retry_after: Option<&'static str>,
}

fn reply(status: StatusCode, body: Value) -> Reply {
    Reply { status, body, retry_after: None }
}

#[derive(Clone)]
struct MockState {
    usage: Arc<HashMap<String, Reply>>,
    token: Reply,
    calls: Arc<Mutex<Vec<String>>>,
}

struct Mock {
    endpoints: Endpoints,
    calls: Arc<Mutex<Vec<String>>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Mock {
    /// `usage` maps a bearer token to its reply; any other token gets 401.
    async fn start(usage: &[(&str, Reply)], token: Reply) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let state = MockState {
            usage: Arc::new(usage.iter().map(|(t, r)| ((*t).to_owned(), r.clone())).collect()),
            token,
            calls: calls.clone(),
        };
        let app = Router::new()
            .route("/api/oauth/usage", get(usage_handler))
            .route("/v1/oauth/token", post(token_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async { let _ = stopped.await; })
                .await
                .unwrap();
        });
        Self {
            endpoints: Endpoints { api_base: base.clone(), token_url: format!("{base}/v1/oauth/token") },
            calls,
            shutdown: Some(shutdown),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

fn respond(reply: &Reply) -> Response {
    let mut response = (reply.status, axum::Json(reply.body.clone())).into_response();
    if let Some(retry_after) = reply.retry_after {
        response.headers_mut().insert("retry-after", retry_after.parse().unwrap());
    }
    response
}

async fn usage_handler(State(state): State<MockState>, headers: HeaderMap) -> Response {
    let token = headers.get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    state.calls.lock().unwrap().push(format!("usage:{token}"));
    match state.usage.get(&token) {
        Some(reply) => respond(reply),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn token_handler(State(state): State<MockState>) -> Response {
    state.calls.lock().unwrap().push("token".to_owned());
    respond(&state.token)
}

// ── fixtures ──────────────────────────────────────────────

fn usage_body() -> Value {
    json!({
        "five_hour": {"utilization": 25.0, "resets_at": "2026-06-22T23:29:59Z"},
        "seven_day": {"utilization": 16.0, "resets_at": "2026-06-26T17:59:59Z"},
        "limits": [
            {"scope": {"model": {"display_name": "Fable"}}, "percent": 100,
             "resets_at": "2026-06-26T17:59:59Z"}
        ]
    })
}

fn expected_usage() -> ClaudeUsage {
    ClaudeUsage {
        five_hour: Some(Window { pct: 25.0, resets_at: Some("2026-06-22T23:29:59Z".into()) }),
        seven_day: Some(Window { pct: 16.0, resets_at: Some("2026-06-26T17:59:59Z".into()) }),
        models: vec![ModelWindow {
            name: "Fable".into(),
            pct: 100.0,
            resets_at: Some("2026-06-26T17:59:59Z".into()),
        }],
        spend: None,
        session_reset: None,
        reset_grants: None,
        next_reset_grant: None,
    }
}

fn ok_usage() -> Reply {
    reply(StatusCode::OK, usage_body())
}

fn rotation() -> Reply {
    reply(StatusCode::OK, json!({"access_token": "new", "expires_in": 3600, "refresh_token": "rt2",
        "scope": "user:inference user:profile"}))
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

fn expired() -> i64 {
    now_ms() - 60_000
}

fn fresh() -> i64 {
    now_ms() + 3_600_000
}

fn oauth(expires_at: i64) -> Value {
    json!({"accessToken": "old", "refreshToken": "rt1", "expiresAt": expires_at,
           "subscriptionType": "max"})
}

/// A profile folder (inside this worktree's `target`) holding `credentials.json`.
fn profile(oauth: Value) -> (tempfile::TempDir, PathBuf) {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    std::fs::create_dir_all(&target).unwrap();
    let dir = tempfile::Builder::new().prefix("refresh-after-401-").tempdir_in(target).unwrap();
    let path = dir.path().join("credentials.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({"claudeAiOauth": oauth, "unrelated": {"keep": true}})).unwrap(),
    ).unwrap();
    (dir, path)
}

async fn inactive(mock: &Mock, dir: &Path) -> Result<ClaudeUsage, UsageError> {
    usage_for_profile(&client(), &mock.endpoints, dir, false, None).await
}

fn assert_rotated(path: &Path) {
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["claudeAiOauth"]["accessToken"], "new", "saved: {saved}");
    assert_eq!(saved["claudeAiOauth"]["refreshToken"], "rt2", "saved: {saved}");
    assert_eq!(saved["claudeAiOauth"]["subscriptionType"], "max", "saved: {saved}");
    assert_eq!(saved["unrelated"], json!({"keep": true}), "saved: {saved}");
}

// ── cases ─────────────────────────────────────────────────

#[tokio::test]
async fn refresh_after_401_01_expired_token_still_accepted_needs_no_refresh() {
    let (dir, path) = profile(oauth(expired()));
    let before = std::fs::read(&path).unwrap();
    let mock = Mock::start(&[("old", ok_usage())], rotation()).await;
    let result = inactive(&mock, dir.path()).await;
    assert_eq!(mock.calls(), vec!["usage:old"], "usage must be asked first with the stored token");
    assert_eq!(result, Ok(expected_usage()));
    assert_eq!(std::fs::read(&path).unwrap(), before, "credentials file must be byte-identical");
}

#[tokio::test]
async fn refresh_after_401_02_expired_token_refused_refreshes_once() {
    let (dir, path) = profile(oauth(expired()));
    let mock = Mock::start(
        &[("old", reply(StatusCode::UNAUTHORIZED, json!({}))), ("new", ok_usage())],
        rotation(),
    ).await;
    let result = inactive(&mock, dir.path()).await;
    assert_eq!(mock.calls(), vec!["usage:old", "token", "usage:new"]);
    assert_eq!(result, Ok(expected_usage()));
    assert_rotated(&path);
}

#[tokio::test]
async fn refresh_after_401_03_fresh_token_refused_refreshes_once() {
    let (dir, path) = profile(oauth(fresh()));
    let mock = Mock::start(
        &[("old", reply(StatusCode::UNAUTHORIZED, json!({}))), ("new", ok_usage())],
        rotation(),
    ).await;
    let result = inactive(&mock, dir.path()).await;
    assert_eq!(mock.calls(), vec!["usage:old", "token", "usage:new"],
        "a 401 for an unexpired stored token must be followed by one refresh");
    assert_eq!(result, Ok(expected_usage()));
    assert_rotated(&path);
}

#[tokio::test]
async fn refresh_after_401_04_rate_limited_does_not_refresh() {
    let (dir, path) = profile(oauth(expired()));
    let before = std::fs::read(&path).unwrap();
    let limited = Reply { status: StatusCode::TOO_MANY_REQUESTS, body: json!({}), retry_after: Some("120") };
    let mock = Mock::start(&[("old", limited)], rotation()).await;
    let result = inactive(&mock, dir.path()).await;
    assert_eq!(mock.calls(), vec!["usage:old"], "a 429 must not spend the refresh token");
    assert_eq!(result, Err(UsageError::RateLimited { retry_after: Some(Duration::from_secs(120)) }));
    assert_eq!(std::fs::read(&path).unwrap(), before, "credentials file must be unchanged");
}

#[tokio::test]
async fn refresh_after_401_05_server_error_does_not_refresh() {
    let (dir, path) = profile(oauth(expired()));
    let before = std::fs::read(&path).unwrap();
    let mock = Mock::start(&[("old", reply(StatusCode::SERVICE_UNAVAILABLE, json!({})))], rotation()).await;
    let result = inactive(&mock, dir.path()).await;
    assert_eq!(mock.calls(), vec!["usage:old"], "a 503 must not spend the refresh token");
    assert_eq!(result, Err(UsageError::Http(503)));
    assert_eq!(std::fs::read(&path).unwrap(), before, "credentials file must be unchanged");
}

#[tokio::test]
async fn refresh_after_401_06_refused_then_dead_refresh_is_unauthorized() {
    let (dir, _path) = profile(oauth(expired()));
    let mock = Mock::start(
        &[("old", reply(StatusCode::UNAUTHORIZED, json!({})))],
        reply(StatusCode::BAD_REQUEST, json!({"error": "invalid_grant"})),
    ).await;
    let result = inactive(&mock, dir.path()).await;
    assert_eq!(mock.calls(), vec!["usage:old", "token"], "usage asked exactly once, then one refresh");
    assert_eq!(result, Err(UsageError::Unauthorized));
}

#[tokio::test]
async fn refresh_after_401_07_refused_then_transient_refresh_is_network() {
    let (dir, _path) = profile(oauth(expired()));
    let mock = Mock::start(
        &[("old", reply(StatusCode::UNAUTHORIZED, json!({})))],
        reply(StatusCode::INTERNAL_SERVER_ERROR, json!({})),
    ).await;
    let result = inactive(&mock, dir.path()).await;
    let calls = mock.calls();
    assert_eq!(calls, vec!["usage:old", "token"], "usage first, then exactly one token request");
    assert_eq!(calls.iter().filter(|call| *call == "token").count(), 1);
    assert!(matches!(result, Err(UsageError::Network(_))), "got {result:?}");
}

#[tokio::test]
async fn refresh_after_401_08_active_expired_live_token_is_never_refreshed() {
    let (dir, _path) = profile(oauth(fresh()));
    let live = oauth(expired());
    let mock = Mock::start(&[("old", ok_usage())], rotation()).await;
    let result = usage_for_profile(&client(), &mock.endpoints, dir.path(), true, Some(&live)).await;
    assert_eq!(result, Err(UsageError::TokenExpired));
    assert!(mock.calls().is_empty(), "calls: {:?}", mock.calls());
}
