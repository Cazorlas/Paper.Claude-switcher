//! `auto --threshold` accepts 40..=99.9 and `--margin` accepts 0..=50.

use std::process::{Command, Output, Stdio};

/// Run `auto <flags> --once --dry-run` against an empty home with no reachable network.
fn auto(flags: &[&str]) -> Output {
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| root.path().join(name);
    // Nothing listens on the discard port, so no request can leave the machine.
    let dead = "http://127.0.0.1:9";
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_paper-claude-switch"));
    cmd.arg("auto")
        .args(flags)
        .args(["--once", "--dry-run"])
        .current_dir(root.path())
        .stdin(Stdio::null())
        .env("CLAUDE_CONFIG_DIR", path("claude"))
        .env("PAPER_CLAUDE_SWITCH_HOME", path("app"))
        .env("HOME", path("home"))
        .env("USERPROFILE", path("home"))
        .env("CODEX_HOME", path("codex"))
        .env("CS_CLAUDE_API_BASE", dead)
        .env("CS_CLAUDE_TOKEN_URL", dead)
        .env("CS_TOKEN_URL", dead)
        .env("CS_USAGE_URL", dead)
        .env("CS_GITHUB_API_URL", dead)
        .env("CS_UPDATE_TTL_SECS", "999999999")
        .env("NO_COLOR", "1");
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy",
        "all_proxy", "CS_PROXY", "RUST_LOG"] {
        cmd.env_remove(key);
    }
    cmd.output().unwrap()
}

fn assert_rejected(flags: &[&str], bounds: [&str; 2]) {
    let output = auto(flags);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{flags:?}: {stderr}");
    // The whole phrase, so a bound is not matched by digits in the rejected value.
    let range = format!("between {} and {}", bounds[0], bounds[1]);
    assert!(stderr.contains(&range), "{flags:?}: expected `{range}` in: {stderr}");
}

fn assert_accepted(flags: &[&str]) {
    let output = auto(flags);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("between"), "{flags:?}: {stderr}");
    assert!(!stderr.contains("invalid value"), "{flags:?}: {stderr}");
}

#[test]
fn threshold_below_40_is_a_usage_error() {
    assert_rejected(&["--threshold", "39.9"], ["40", "99.9"]);
}

#[test]
fn threshold_of_100_is_a_usage_error() {
    assert_rejected(&["--threshold", "100"], ["40", "99.9"]);
}

#[test]
fn threshold_zero_or_not_a_number_is_a_usage_error() {
    for value in ["0", "150", "abc", "NaN", "inf"] {
        assert_rejected(&["--threshold", value], ["40", "99.9"]);
    }
}

#[test]
fn margin_above_50_is_a_usage_error() {
    assert_rejected(&["--margin", "51"], ["0", "50"]);
}

#[test]
fn negative_or_not_a_number_margin_is_a_usage_error() {
    for flag in ["--margin=-1", "--margin=abc", "--margin=NaN"] {
        assert_rejected(&[flag], ["0", "50"]);
    }
}

#[test]
fn threshold_bounds_are_accepted() {
    assert_accepted(&["--threshold", "40"]);
    assert_accepted(&["--threshold", "99.9"]);
}

#[test]
fn margin_bounds_are_accepted() {
    assert_accepted(&["--margin", "0"]);
    assert_accepted(&["--margin", "50"]);
}
