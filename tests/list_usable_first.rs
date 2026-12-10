//! `list --usable-first` and the availability judgement (port of upstream
//! claude-swap 9f2cfd9). Pure API cases first, then the CLI against a mock
//! server in a temp home.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use claude_switch::usage::{Availability, UsageInfo, WindowUsage, availability, usable_first_order};
use serde_json::{Value, json};

// ── pure API ─────────────────────────────────────────────

const NOW: i64 = 1_800_000_000;

fn window(used: f64, resets_at: Option<i64>) -> Option<WindowUsage> {
    Some(WindowUsage { used_percent: Some(used), resets_at, window_minutes: None })
}

fn usage(primary: Option<WindowUsage>, secondary: Option<WindowUsage>) -> UsageInfo {
    UsageInfo { primary, secondary, ..Default::default() }
}

#[test]
fn below_full_is_usable() {
    let u = usage(window(99.0, Some(NOW + 600)), window(50.0, Some(NOW + 86_400)));
    assert_eq!(availability(&u, NOW), Availability::Usable);
}

#[test]
fn full_5h_blocks_until_its_reset() {
    let u = usage(window(100.0, Some(NOW + 7200)), window(40.0, Some(NOW + 600)));
    assert_eq!(availability(&u, NOW), Availability::Blocked { until: Some(NOW + 7200) });
}

#[test]
fn full_7d_blocks_until_its_reset() {
    let u = usage(window(40.0, Some(NOW + 600)), window(100.0, Some(NOW + 7200)));
    assert_eq!(availability(&u, NOW), Availability::Blocked { until: Some(NOW + 7200) });
}

#[test]
fn both_full_blocks_until_the_latest_reset() {
    let u = usage(window(100.0, Some(NOW + 1800)), window(100.0, Some(NOW + 3 * 86_400)));
    assert_eq!(availability(&u, NOW), Availability::Blocked { until: Some(NOW + 3 * 86_400) });
}

#[test]
fn full_window_whose_reset_passed_blocks_nothing() {
    let u = usage(window(100.0, Some(NOW - 60)), window(30.0, Some(NOW + 86_400)));
    assert_eq!(availability(&u, NOW), Availability::Usable);
}

#[test]
fn passed_full_window_does_not_hide_a_live_full_one() {
    let u = usage(window(100.0, Some(NOW - 60)), window(100.0, Some(NOW + 86_400)));
    assert_eq!(availability(&u, NOW), Availability::Blocked { until: Some(NOW + 86_400) });
}

#[test]
fn full_window_without_reset_blocks_with_no_known_end() {
    let u = usage(window(100.0, None), window(100.0, Some(NOW + 86_400)));
    assert_eq!(availability(&u, NOW), Availability::Blocked { until: None });
}

#[test]
fn no_window_is_unknown() {
    assert_eq!(availability(&UsageInfo::default(), NOW), Availability::Unknown);
}

#[test]
fn account_limited_blocks_with_no_known_end() {
    let mut u = usage(window(5.0, Some(NOW + 600)), window(5.0, Some(NOW + 86_400)));
    u.account_limited = true;
    assert_eq!(availability(&u, NOW), Availability::Blocked { until: None });
}

#[test]
fn order_usable_then_soonest_free_then_unknown() {
    let items = [
        Availability::Blocked { until: Some(NOW + 86_400 + 1800) },
        Availability::Unknown,
        Availability::Blocked { until: Some(NOW + 2400) },
        Availability::Usable,
    ];
    assert_eq!(usable_first_order(&items), vec![3, 2, 0, 1]);
}

#[test]
fn order_keeps_ties_in_place() {
    let items = [Availability::Usable, Availability::Unknown, Availability::Usable];
    assert_eq!(usable_first_order(&items), vec![0, 2, 1]);
}

#[test]
fn order_puts_known_end_before_no_known_end() {
    let items = [Availability::Blocked { until: None }, Availability::Blocked { until: Some(NOW + 60) }];
    assert_eq!(usable_first_order(&items), vec![1, 0]);
}

// ── CLI fixture ──────────────────────────────────────────

struct Mock {
    base: String,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Mock {
    async fn start() -> Self {
        let app = Router::new()
            .route("/api/oauth/usage", get(usage_handler))
            .route("/v1/oauth/token", post(unauthorized))
            .route("/legacy", get(unauthorized).post(unauthorized));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async { let _ = stopped.await; })
                .await
                .unwrap();
        });
        Self { base, shutdown: Some(shutdown) }
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

async fn unauthorized() -> StatusCode {
    StatusCode::UNAUTHORIZED
}

fn in_minutes(minutes: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::minutes(minutes)).to_rfc3339()
}

/// p1: 7d full, frees in 1d30m (its 5h is low and resets sooner);
/// p2: usage request fails; p3: 5h full, frees in 40m; p4: low on both.
async fn usage_handler(headers: HeaderMap) -> Response {
    let token = headers.get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    let body = match token {
        "tok1" => json!({
            "five_hour": {"utilization": 20.0, "resets_at": in_minutes(10)},
            "seven_day": {"utilization": 100.0, "resets_at": in_minutes(24 * 60 + 30)}
        }),
        "tok2" => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        "tok3" => json!({
            "five_hour": {"utilization": 100.0, "resets_at": in_minutes(40)},
            "seven_day": {"utilization": 30.0, "resets_at": in_minutes(5 * 24 * 60)}
        }),
        "tok4" => json!({
            "five_hour": {"utilization": 10.0, "resets_at": in_minutes(5 * 60)},
            "seven_day": {"utilization": 10.0, "resets_at": in_minutes(7 * 24 * 60)}
        }),
        _ => return StatusCode::UNAUTHORIZED.into_response(),
    };
    axum::Json(body).into_response()
}

fn write_json(path: impl AsRef<Path>, value: &Value) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn oauth(token: &str) -> Value {
    json!({
        "accessToken": token, "refreshToken": format!("r{token}"),
        "expiresAt": chrono::Utc::now().timestamp_millis() + 3_600_000,
        "subscriptionType": "max"
    })
}

fn account(n: u32) -> Value {
    json!({"accountUuid": format!("U{n}"), "emailAddress": format!("user{n}@x.com")})
}

struct Fixture {
    root: tempfile::TempDir,
    mock: Mock,
}

impl Fixture {
    /// Four saved profiles p1..p4; p4 is the live, current account.
    async fn new() -> Self {
        // Keep every fixture and child-process home inside this worktree.
        let root = tempfile::Builder::new().prefix("usable-first-")
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        for dir in ["claude", "app", "home", "codex"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let f = Self { root, mock: Mock::start().await };
        for n in 1..=4 {
            let dir = f.path("app/profiles").join(format!("p{n}"));
            write_json(dir.join("credentials.json"), &json!({"claudeAiOauth": oauth(&format!("tok{n}"))}));
            write_json(dir.join("account.json"), &account(n));
        }
        write_json(f.path("claude/.credentials.json"), &json!({"claudeAiOauth": oauth("tok4")}));
        write_json(f.path("claude/.claude.json"), &json!({"oauthAccount": account(4)}));
        fs::write(f.path("app/current"), "p4").unwrap();
        f
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_paper-claude-switch"));
        cmd.args(args).current_dir(self.root.path())
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .env("CLAUDE_CONFIG_DIR", self.path("claude"))
            .env("PAPER_CLAUDE_SWITCH_HOME", self.path("app"))
            .env("HOME", self.path("home"))
            .env("USERPROFILE", self.path("home"))
            .env("CODEX_HOME", self.path("codex"))
            .env("CS_CLAUDE_API_BASE", &self.mock.base)
            .env("CS_CLAUDE_TOKEN_URL", format!("{}/v1/oauth/token", self.mock.base))
            .env("CS_TOKEN_URL", format!("{}/legacy", self.mock.base))
            .env("CS_USAGE_URL", format!("{}/legacy", self.mock.base))
            .env("CS_GITHUB_API_URL", &self.mock.base)
            .env("CS_UPDATE_TTL_SECS", "999999999")
            .env("NO_COLOR", "1");
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy",
            "all_proxy", "CS_PROXY", "RUST_LOG"] {
            cmd.env_remove(key);
        }
        output_with_timeout(&mut cmd)
    }
}

fn output_with_timeout(cmd: &mut Command) -> Output {
    let mut child = cmd.spawn().unwrap();
    let read_pipe = |mut pipe: Box<dyn Read + Send>| thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let stdout = read_pipe(Box::new(child.stdout.take().unwrap()));
    let stderr = read_pipe(Box::new(child.stderr.take().unwrap()));
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Output { status, stdout: stdout.join().unwrap(), stderr: stderr.join().unwrap() };
        }
        if started.elapsed() >= Duration::from_secs(30) {
            // This is exclusively the command spawned by this test.
            child.kill().unwrap();
            child.wait().unwrap();
            let stdout = stdout.join().unwrap();
            let stderr = stderr.join().unwrap();
            panic!("command timed out: {cmd:?}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn stdout_of(output: &Output) -> String {
    assert!(output.status.success(), "status: {}; stdout: {}; stderr: {}",
        output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Account header lines as (printed number, alias, whole line).
fn headers(stdout: &str) -> Vec<(String, String, String)> {
    stdout.lines().filter_map(|line| {
        let mut words = line.trim_start_matches(['*', ' ']).split_whitespace();
        let number = words.next()?.strip_suffix('.')?;
        number.parse::<usize>().ok()?;
        let alias = words.next()?;
        ["p1", "p2", "p3", "p4"].contains(&alias)
            .then(|| (number.to_owned(), alias.to_owned(), line.to_owned()))
    }).collect()
}

fn rows(output: &Output) -> Vec<Value> {
    let stdout = stdout_of(output);
    let value: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|error| panic!("invalid JSON: {error}; stdout: {stdout}"));
    value["profiles"].as_array().unwrap().clone()
}

fn aliases(rows: &[Value]) -> Vec<&str> {
    rows.iter().map(|row| row["alias"].as_str().unwrap()).collect()
}

fn usable_at(row: &Value) -> i64 {
    let text = row["usable_at"].as_str()
        .unwrap_or_else(|| panic!("usable_at missing or not a string: {row}"));
    chrono::DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|error| panic!("usable_at {text:?} is not RFC 3339: {error}"))
        .timestamp()
}

fn assert_near(actual: i64, expected: i64, what: &str) {
    assert!((actual - expected).abs() <= 120, "{what}: {actual} not within 2 min of {expected}");
}

// ── CLI cases ────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_usable_first_orders_and_keeps_original_numbers() {
    let f = Fixture::new().await;
    let stdout = stdout_of(&f.run(&["list", "--usable-first"]));
    let found = headers(&stdout);
    let order: Vec<(&str, &str)> = found.iter().map(|(n, a, _)| (n.as_str(), a.as_str())).collect();
    assert_eq!(order, vec![("4", "p4"), ("3", "p3"), ("1", "p1"), ("2", "p2")], "{stdout}");
    let line = |alias: &str| found.iter().find(|(_, a, _)| a == alias).unwrap().2.clone();
    let p3 = line("p3");
    assert!(p3.contains("usable in ~40m") || p3.contains("usable in ~39m"), "p3 header: {p3}");
    let p1 = line("p1");
    assert!(p1.contains("usable in ~1d"), "p1 header: {p1}");
    assert!(!line("p4").contains("usable in"), "{stdout}");
    assert!(!line("p2").contains("usable in"), "{stdout}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_list_keeps_order_and_shows_no_usable_in() {
    let f = Fixture::new().await;
    let stdout = stdout_of(&f.run(&["list"]));
    let order: Vec<(String, String)> = headers(&stdout).into_iter().map(|(n, a, _)| (n, a)).collect();
    let expected: Vec<(String, String)> = (1..=4).map(|n| (n.to_string(), format!("p{n}"))).collect();
    assert_eq!(order, expected, "{stdout}");
    assert!(!stdout.contains("usable in"), "{stdout}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_json_carries_usable_at_without_the_flag() {
    let f = Fixture::new().await;
    let started = chrono::Utc::now().timestamp();
    let rows = rows(&f.run(&["--json", "list"]));
    assert_eq!(aliases(&rows), vec!["p1", "p2", "p3", "p4"]);
    assert_near(usable_at(&rows[0]), started + (24 * 60 + 30) * 60, "p1 usable_at");
    assert!(rows[1].get("usable_at").is_none(), "p2: {}", rows[1]);
    assert_near(usable_at(&rows[2]), started + 40 * 60, "p3 usable_at");
    assert!(rows[3].get("usable_at").is_none(), "p4: {}", rows[3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_json_usable_first_reorders_rows() {
    let f = Fixture::new().await;
    let rows = rows(&f.run(&["--json", "list", "--usable-first"]));
    assert_eq!(aliases(&rows), vec!["p4", "p3", "p1", "p2"]);
    let current: Vec<bool> = rows.iter().map(|row| row["is_current"].as_bool().unwrap()).collect();
    assert_eq!(current, vec![true, false, false, false]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn use_rejects_usable_first() {
    let f = Fixture::new().await;
    let output = f.run(&["use", "--usable-first"]);
    assert!(!output.status.success(), "stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}
