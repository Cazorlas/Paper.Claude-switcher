// Accounts with no overall 7d window (Team and Enterprise seats report
// `seven_day: null`) show their most relevant per-model weekly window instead.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use claude_switch::usage::{AdditionalRateLimit, UsageInfo, WindowUsage, weekly_stand_in};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_paper-claude-switch");
const NOW: i64 = 1_800_000_000;
const LATER: Option<i64> = Some(NOW + 86_400);
const PASSED: Option<i64> = Some(NOW - 86_400);

fn window(used: f64, resets_at: Option<i64>, minutes: i64) -> WindowUsage {
    WindowUsage { used_percent: Some(used), resets_at, window_minutes: Some(minutes) }
}

/// A per-model weekly limit.
fn model(name: Option<&str>, used: f64, resets_at: Option<i64>) -> AdditionalRateLimit {
    AdditionalRateLimit {
        limit_name: name.map(str::to_owned),
        secondary: Some(window(used, resets_at, 10_080)),
        ..Default::default()
    }
}

/// Usage with a 39% 5h window and the given 7d window and per-model limits.
fn usage(secondary: Option<WindowUsage>, additional: Vec<AdditionalRateLimit>) -> UsageInfo {
    UsageInfo {
        primary: Some(window(39.0, LATER, 300)),
        secondary,
        additional_limits: additional,
        ..Default::default()
    }
}

fn stand_in(name: &str, used: f64) -> Option<(String, f64)> {
    Some((name.to_owned(), used))
}

#[test]
fn the_only_model_window_stands_in_for_a_missing_7d() {
    let u = usage(None, vec![model(Some("Fable"), 4.0, LATER)]);
    assert_eq!(weekly_stand_in(&u, NOW), stand_in("Fable", 4.0));
}

#[test]
fn a_passed_reset_loses_to_any_live_window() {
    let u = usage(
        None,
        vec![
            model(Some("Fable"), 100.0, PASSED),
            model(Some("Opus"), 30.0, LATER),
            model(Some("Sonnet"), 12.0, LATER),
        ],
    );
    assert_eq!(weekly_stand_in(&u, NOW), stand_in("Opus", 30.0));
}

#[test]
fn an_overall_7d_window_needs_no_stand_in() {
    let u = usage(Some(window(18.0, LATER, 10_080)), vec![model(Some("Fable"), 55.0, LATER)]);
    assert_eq!(weekly_stand_in(&u, NOW), None);
}

#[test]
fn no_model_windows_means_no_stand_in() {
    assert_eq!(weekly_stand_in(&usage(None, Vec::new()), NOW), None);
}

#[test]
fn a_window_without_a_name_is_skipped() {
    let u = usage(None, vec![model(None, 80.0, LATER), model(Some("Sonnet"), 12.0, LATER)]);
    assert_eq!(weekly_stand_in(&u, NOW), stand_in("Sonnet", 12.0));
}

#[test]
fn a_window_without_a_reset_counts_as_not_passed() {
    let u = usage(None, vec![model(Some("Opus"), 30.0, None), model(Some("Sonnet"), 12.0, LATER)]);
    assert_eq!(weekly_stand_in(&u, NOW), stand_in("Opus", 30.0));
}

fn write_json(path: impl AsRef<Path>, value: &Value) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

/// Run `statusline` on `rate_limits` in a temp home whose live account is the
/// saved profile `personal`. Its cached last reading, as an earlier `list`
/// leaves it, has no 7d window and a Fable weekly window at 4%.
fn statusline_line(rate_limits: Value) -> String {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&target).unwrap();
    let root = tempfile::Builder::new()
        .prefix("weekly-stand-in-")
        .tempdir_in(target)
        .unwrap();
    let path = |relative: &str| root.path().join(relative);
    for dir in ["claude", "app", "home", "codex"] {
        fs::create_dir_all(path(dir)).unwrap();
    }

    let now = chrono::Utc::now().timestamp();
    let credentials = json!({"claudeAiOauth": {
        "accessToken": "tokA", "refreshToken": "rtA",
        "expiresAt": chrono::Utc::now().timestamp_millis() + 3_600_000,
        "subscriptionType": "team"
    }});
    let account = json!({"accountUuid": "U1", "emailAddress": "a@x.com"});
    write_json(path("claude/.credentials.json"), &credentials);
    write_json(path("claude/.claude.json"), &json!({"oauthAccount": account}));
    write_json(path("app/profiles/personal/credentials.json"), &credentials);
    write_json(path("app/profiles/personal/account.json"), &account);
    fs::write(path("app/current"), "personal").unwrap();
    write_json(
        path("app/cache.json"),
        &json!({"entries": {"personal": {
            "ts": now,
            "api_ts": now,
            "primary_used": 20.0,
            "primary_reset": now + 3600,
            "primary_window_minutes": 300,
            "secondary_used": null,
            "secondary_reset": null,
            "additional_limits": [{
                "limit_name": "Fable",
                "secondary": {"used_percent": 4.0, "resets_at": now + 86_400, "window_minutes": 10080}
            }]
        }}}),
    );

    // Nothing listens there: `statusline` must not use the network anyway.
    let nowhere = "http://127.0.0.1:9";
    let mut cmd = Command::new(BIN);
    cmd.arg("statusline")
        .current_dir(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("CLAUDE_CONFIG_DIR", path("claude"))
        .env("PAPER_CLAUDE_SWITCH_HOME", path("app"))
        .env("HOME", path("home"))
        .env("USERPROFILE", path("home"))
        .env("CODEX_HOME", path("codex"))
        .env("CS_CLAUDE_API_BASE", nowhere)
        .env("CS_CLAUDE_TOKEN_URL", format!("{nowhere}/v1/oauth/token"))
        .env("CS_GITHUB_API_URL", nowhere)
        .env("CS_UPDATE_TTL_SECS", "999999999")
        .env("NO_COLOR", "1");
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy",
        "all_proxy", "CS_PROXY", "RUST_LOG"] {
        cmd.env_remove(key);
    }
    let mut child = cmd.spawn().unwrap();
    let input = serde_json::to_vec(&json!({"rate_limits": rate_limits})).unwrap();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim_end().to_owned()
}

#[test]
fn statusline_shows_the_model_window_when_there_is_no_7d() {
    let now = chrono::Utc::now().timestamp();
    let line = statusline_line(json!({
        "five_hour": {"used_percentage": 39, "resets_at": now + 3600}
    }));
    assert_eq!(line, "personal 5h 39% \u{b7} Fable 4%");
}

#[test]
fn statusline_prefers_the_overall_7d_window() {
    let now = chrono::Utc::now().timestamp();
    let line = statusline_line(json!({
        "five_hour": {"used_percentage": 39, "resets_at": now + 3600},
        "seven_day": {"used_percentage": 18, "resets_at": now + 86_400}
    }));
    assert_eq!(line, "personal 5h 39% \u{b7} 7d 18%");
}
