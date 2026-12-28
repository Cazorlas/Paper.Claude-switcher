// `auto --once` and its cooldown (rows A7-A10): the time of the last switch
// comes from the switch journal, so a manual switch counts too. Every command
// runs on temp homes and a local mock of the usage endpoint.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use claude_switch::tokens::journal;
use serde_json::{Value, json};

/// Account U1 (tokA, live) is at 95% of its 5h window, U2 (tokB) at 5%.
async fn usage_handler(headers: HeaderMap) -> Response {
    let five = match headers.get("authorization").and_then(|value| value.to_str().ok()) {
        Some("Bearer tokA") => 95.0,
        Some("Bearer tokB") => 5.0,
        _ => return StatusCode::UNAUTHORIZED.into_response(),
    };
    let reset = |hours| (chrono::Utc::now() + chrono::Duration::hours(hours)).to_rfc3339();
    axum::Json(json!({
        "five_hour": {"utilization": five, "resets_at": reset(4)},
        "seven_day": {"utilization": 5.0, "resets_at": reset(100)}
    }))
    .into_response()
}

fn write_json(path: impl AsRef<Path>, value: &Value) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn credentials(token: &str) -> Value {
    json!({"claudeAiOauth": {
        "accessToken": token,
        "refreshToken": format!("rt-{token}"),
        "expiresAt": chrono::Utc::now().timestamp_millis() + 3_600_000,
        "subscriptionType": "max"
    }})
}

fn account(uuid: &str) -> Value {
    json!({"accountUuid": uuid, "emailAddress": format!("{uuid}@x.com")})
}

struct Fx {
    root: tempfile::TempDir,
    base: String,
}

impl Fx {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route("/api/oauth/usage", get(usage_handler));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let fx = Self { root: tempfile::tempdir().unwrap(), base };
        fs::create_dir_all(fx.path("home")).unwrap();
        write_json(fx.path("claude/.credentials.json"), &credentials("tokA"));
        write_json(fx.path("claude/.claude.json"), &json!({"oauthAccount": account("U1")}));
        for (alias, token, uuid) in [("personal", "tokA", "U1"), ("work", "tokB", "U2")] {
            let dir = fx.path("app/profiles").join(alias);
            write_json(dir.join("credentials.json"), &credentials(token));
            write_json(dir.join("account.json"), &account(uuid));
        }
        fs::write(fx.path("app/current"), "personal").unwrap();
        fx
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    /// Journals a switch from U2 to U1 made `secs` ago.
    fn switched_ago(&self, secs: i64) {
        let ts_ms = chrono::Utc::now().timestamp_millis() - secs * 1000;
        journal::append(&self.path("app"), Some("U2"), "U1", None, ts_ms);
        assert_eq!(journal::read(&self.path("app")).len(), 1);
    }

    /// Runs `--json auto --once <extra>`.
    fn auto_once(&self, extra: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_paper-claude-switch"));
        cmd.args(["--json", "auto", "--once"])
            .args(extra)
            .current_dir(self.root.path())
            .stdin(Stdio::null())
            .env("CLAUDE_CONFIG_DIR", self.path("claude"))
            .env("PAPER_CLAUDE_SWITCH_HOME", self.path("app"))
            .env("HOME", self.path("home"))
            .env("USERPROFILE", self.path("home"))
            .env("CS_CLAUDE_API_BASE", &self.base)
            .env("CS_CLAUDE_TOKEN_URL", format!("{}/v1/oauth/token", self.base))
            .env("CS_GITHUB_API_URL", &self.base)
            .env("CS_UPDATE_TTL_SECS", "999999999")
            .env("NO_COLOR", "1");
        for key in [
            "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy",
            "CS_PROXY", "RUST_LOG",
        ] {
            cmd.env_remove(key);
        }
        cmd.output().unwrap()
    }

    fn live_uuid(&self) -> Value {
        let config: Value =
            serde_json::from_slice(&fs::read(self.path("claude/.claude.json")).unwrap()).unwrap();
        config["oauthAccount"]["accountUuid"].clone()
    }
}

/// The single JSON event of `--once`.
fn event(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("stdout is not one JSON event ({e}): {output:?}"))
}

fn assert_switched(fx: &Fx, output: &Output) {
    assert_eq!(event(output)["event"], "switched", "{output:?}");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(fx.live_uuid(), "U2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a7_no_journal_switches() {
    let fx = Fx::new().await;
    let output = fx.auto_once(&[]);
    assert_switched(&fx, &output);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a8_a_switch_60s_ago_holds_the_next_one() {
    let fx = Fx::new().await;
    fx.switched_ago(60);
    let before = fs::read(fx.path("claude/.credentials.json")).unwrap();

    let output = fx.auto_once(&[]);

    let event = event(&output);
    assert_eq!(event["event"], "cooldown", "switched 60 s after another switch: {event}");
    assert_eq!(event["from"], "personal", "{event}");
    assert_eq!(event["to"], "work", "{event}");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(fs::read(fx.path("claude/.credentials.json")).unwrap(), before);
    assert_eq!(fx.live_uuid(), "U1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a9_a_shorter_cooldown_has_passed() {
    let fx = Fx::new().await;
    fx.switched_ago(60);
    let output = fx.auto_once(&["--cooldown", "30"]);
    assert_switched(&fx, &output);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a10_a_switch_400s_ago_is_past_the_default_cooldown() {
    let fx = Fx::new().await;
    fx.switched_ago(400);
    let output = fx.auto_once(&[]);
    assert_switched(&fx, &output);
}
