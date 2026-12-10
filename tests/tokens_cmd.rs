//! `tokens` part B, command half: `paper-claude-switch tokens [--hours N]
//! [--limit N]` (port of upstream claude-swap `cswap tokens`, ff09e2b + 968186b).
//!
//! Each request is credited to the saved profile whose account was live at
//! its send time, read from the switch journal `<app home>/switches.jsonl`;
//! `use` appends to that journal. Hermetic: every home, config and app folder
//! is a temp dir under `target/`, and every network URL points at an unused
//! local address (no test here needs the network).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};

const MODEL: &str = "claude-opus-5-5";
/// Nothing listens here; a stray request fails fast instead of leaving the machine.
const UNUSED: &str = "http://127.0.0.1:9";
const HEADER_24: &str = "Tokens from this computer's Claude Code logs, last 24h \
    (sent = input + cache read + cache write; received = output)";
const FOOTER: &str = "Only this computer's Claude Code logs are visible; \
    per-account figures are an estimate from the switch journal.";

// ── time ──

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

/// A fixed recent time in whole seconds, an hour before now: every record of
/// these tests lies between `base()` and `base() + 1200`.
fn base() -> f64 {
    (now() - 3600.0).floor()
}

fn iso(ts: f64) -> String {
    DateTime::from_timestamp(ts.floor() as i64, 0)
        .unwrap()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

// ── transcript records (as in tests/tokens_ledger.rs) ──

fn user(ts: f64, text: &str) -> Value {
    json!({
        "type": "user",
        "timestamp": iso(ts),
        "cwd": "/x/myproject",
        "message": {"role": "user", "content": text},
    })
}

fn reply(ts: f64, id: &str, input: u64, cache_read: u64, cache_write: u64, output: u64) -> Value {
    json!({
        "type": "assistant",
        "timestamp": iso(ts),
        "cwd": "/x/myproject",
        "message": {
            "id": id,
            "model": MODEL,
            "role": "assistant",
            "content": [{"type": "text", "text": "secret reply"}],
            "usage": {
                "input_tokens": input,
                "cache_read_input_tokens": cache_read,
                "cache_creation_input_tokens": cache_write,
                "output_tokens": output,
            },
        },
    })
}

// ── accounts (as in tests/claude_cli.rs) ──

fn write_json(path: impl AsRef<Path>, value: &Value) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn oauth(token: &str, refresh: &str) -> Value {
    let expires_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
    json!({
        "accessToken": token, "refreshToken": refresh,
        "expiresAt": expires_at, "subscriptionType": "max"
    })
}

fn account(uuid: &str, email: &str, org: &str) -> Value {
    json!({"accountUuid": uuid, "emailAddress": email, "organizationUuid": org})
}

// ── fixture ──

/// Profiles `personal` (U1/O1) and `work` (U2/O2); the live login is U1.
struct Fx {
    root: tempfile::TempDir,
}

impl Fx {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("tokens-cmd-")
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))
            .unwrap();
        for dir in ["claude", "app", "home", "codex"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let fx = Self { root };
        let a = oauth("tokA", "rtA");
        let b = oauth("tokB", "rtB");
        fx.live(&a, &account("U1", "a@x.com", "O1"));
        fx.profile("personal", &a, &account("U1", "a@x.com", "O1"));
        fx.profile("work", &b, &account("U2", "b@x.com", "O2"));
        fs::write(fx.path("app/current"), "personal").unwrap();
        fx
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn live(&self, oauth: &Value, account: &Value) {
        write_json(self.path("claude/.credentials.json"), &json!({
            "claudeAiOauth": oauth, "mcpOAuth": {"m": 1}
        }));
        write_json(self.path("claude/.claude.json"), &json!({
            "oauthAccount": account, "projects": {"p": 1}
        }));
    }

    fn profile(&self, alias: &str, oauth: &Value, account: &Value) {
        let dir = self.path("app/profiles").join(alias);
        write_json(dir.join("credentials.json"), &json!({"claudeAiOauth": oauth}));
        write_json(dir.join("account.json"), account);
    }

    /// `<claude>/projects/p/<session>.jsonl`, one JSON line per record.
    fn transcript(&self, session: &str, records: &[Value]) {
        let path = self.path("claude/projects/p").join(format!("{session}.jsonl"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = String::new();
        for record in records {
            text.push_str(&serde_json::to_string(record).unwrap());
            text.push('\n');
        }
        fs::write(path, text).unwrap();
    }

    /// Writes `<app>/switches.jsonl` by hand: `(ts seconds, from, to, toOrg)`.
    fn journal(&self, entries: &[(f64, Option<&str>, &str, Option<&str>)]) {
        let mut text = String::new();
        for (ts, from, to, org) in entries {
            let line = json!({"ts": (ts * 1000.0) as i64, "fromUuid": from, "toUuid": to, "toOrg": org});
            text.push_str(&line.to_string());
            text.push('\n');
        }
        fs::write(self.path("app/switches.jsonl"), text).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_paper-claude-switch"));
        cmd.args(args).current_dir(self.root.path())
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .env("CLAUDE_CONFIG_DIR", self.path("claude"))
            .env("PAPER_CLAUDE_SWITCH_HOME", self.path("app"))
            .env("HOME", self.path("home"))
            .env("USERPROFILE", self.path("home"))
            .env("CODEX_HOME", self.path("codex"))
            .env("CS_CLAUDE_API_BASE", UNUSED)
            .env("CS_CLAUDE_TOKEN_URL", format!("{UNUSED}/v1/oauth/token"))
            .env("CS_TOKEN_URL", format!("{UNUSED}/legacy"))
            .env("CS_USAGE_URL", format!("{UNUSED}/legacy"))
            .env("CS_GITHUB_API_URL", UNUSED)
            .env("CS_UPDATE_TTL_SECS", "999999999")
            .env("NO_COLOR", "1");
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy",
            "all_proxy", "CS_PROXY", "RUST_LOG"] {
            cmd.env_remove(key);
        }
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        output_with_timeout(&mut self.command(args))
    }

    /// Runs `--json <args>`, asserts exit 0 and parses stdout.
    fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let output = self.run(&all);
        success(&output);
        report(&output)
    }

    /// Runs `<args>` as text, asserts exit 0 and returns stdout.
    fn text(&self, args: &[&str]) -> String {
        let output = self.run(args);
        success(&output);
        String::from_utf8_lossy(&output.stdout).into_owned()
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

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!(
        "invalid JSON: {error}; status: {}; stdout: {}; stderr: {}",
        output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)
    ))
}

fn success(output: &Output) {
    assert!(output.status.success(), "status: {}; stdout: {}; stderr: {}",
        output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

// ── helpers on the JSON report ──

fn prompts(v: &Value) -> &Vec<Value> {
    v["prompts"].as_array().unwrap_or_else(|| panic!("prompts not an array: {v}"))
}

fn prompt_accounts(v: &Value) -> Vec<String> {
    prompts(v).iter().map(|p| p["account"].as_str().unwrap_or("<none>").to_owned()).collect()
}

fn keys(v: &Value) -> Vec<String> {
    v.as_object().unwrap_or_else(|| panic!("not an object: {v}")).keys().cloned().collect()
}

fn is_rfc3339_seconds_z(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

// ── C1. each request goes to the account live at its send time ──

#[test]
fn c1_requests_credited_to_account_live_at_send_time() {
    let fx = Fx::new();
    let t = base();
    fx.journal(&[(t + 500.0, Some("U1"), "U2", Some("O2"))]);
    fx.transcript("s1", &[
        user(t + 100.0, "secret prompt"),
        reply(t + 105.0, "m1", 10, 20, 0, 5),
        user(t + 700.0, "secret prompt two"),
        reply(t + 705.0, "m2", 7, 0, 0, 2),
    ]);

    let v = fx.json(&["tokens"]);
    assert_eq!(prompt_accounts(&v), vec!["personal", "work"], "{v}");
    assert_eq!(v["totals"]["personal"]["calls"], 1, "{v}");
    assert_eq!(v["totals"]["personal"]["sent"], 30, "{v}");
    assert_eq!(v["totals"]["work"]["calls"], 1, "{v}");
    assert_eq!(v["totals"]["work"]["sent"], 7, "{v}");
}

// ── C2. the send time is the trigger's time, not the reply's ──

#[test]
fn c2_send_time_is_trigger_time() {
    let fx = Fx::new();
    let t = base();
    fx.journal(&[(t + 500.0, Some("U1"), "U2", Some("O2"))]);
    fx.transcript("s1", &[user(t + 490.0, "secret prompt"), reply(t + 510.0, "m1", 10, 0, 0, 1)]);

    let v = fx.json(&["tokens"]);
    assert_eq!(prompt_accounts(&v), vec!["personal"], "{v}");
    assert_eq!(v["totals"]["personal"]["calls"], 1, "{v}");
}

// ── C3. one prompt split across a switch ──

#[test]
fn c3_prompt_split_across_switch() {
    let fx = Fx::new();
    let t = base();
    fx.journal(&[(t + 500.0, Some("U1"), "U2", Some("O2"))]);
    // m2 comes more than 15 minutes after m1, so its send time is its own (t+1100).
    fx.transcript("s1", &[
        user(t + 100.0, "secret prompt"),
        reply(t + 105.0, "m1", 10, 20, 0, 5),
        reply(t + 1100.0, "m2", 7, 0, 0, 2),
    ]);

    let v = fx.json(&["tokens"]);
    let rows = prompts(&v);
    assert_eq!(rows.len(), 1, "{v}");
    let row = &rows[0];
    assert_eq!(row["account"], "personal", "{v}");
    assert_eq!(keys(&row["accounts"]), vec!["personal", "work"], "{v}");
    assert_eq!(row["accounts"]["personal"], json!({"calls": 1, "sent": 30, "received": 5}), "{v}");
    assert_eq!(row["accounts"]["work"], json!({"calls": 1, "sent": 7, "received": 2}), "{v}");
    assert_eq!(row["calls"], 2, "{v}");
    assert_eq!(v["totals"]["personal"]["prompts"], 1, "{v}");
    assert_eq!(v["totals"]["work"]["prompts"], 1, "{v}");

    let text = fx.text(&["tokens"]);
    assert!(text.contains("personal>work"), "{text}");
}

// ── C4. a request less than 60 s after a switch is uncertain ──

#[test]
fn c4_uncertain_just_after_switch() {
    for (offset, uncertain_calls, uncertain_sent) in [(30.0, 1, 30), (90.0, 0, 0)] {
        let fx = Fx::new();
        let t = base();
        fx.journal(&[(t + 500.0, Some("U1"), "U2", Some("O2"))]);
        fx.transcript("s1", &[
            user(t + 500.0 + offset, "secret prompt"),
            reply(t + 505.0 + offset, "m1", 10, 20, 0, 5),
        ]);

        let v = fx.json(&["tokens"]);
        let work = &v["totals"]["work"];
        assert_eq!(work["calls"], 1, "{offset} s: {v}");
        assert_eq!(work["uncertainCalls"], uncertain_calls, "{offset} s: {v}");
        assert_eq!(work["uncertainSent"], uncertain_sent, "{offset} s: {v}");
    }
}

// ── C5. the journal keys by uuid, so a renamed profile keeps its requests ──

#[test]
fn c5_renamed_profile_keeps_its_requests() {
    let fx = Fx::new();
    let t = base();
    fx.journal(&[(t + 500.0, Some("U1"), "U2", Some("O2"))]);
    fx.transcript("s1", &[user(t + 700.0, "secret prompt"), reply(t + 705.0, "m1", 10, 0, 0, 1)]);
    fs::rename(fx.path("app/profiles/work"), fx.path("app/profiles/job")).unwrap();

    let v = fx.json(&["tokens"]);
    assert_eq!(keys(&v["totals"]), vec!["job"], "{v}");
    assert_eq!(v["totals"]["job"]["calls"], 1, "{v}");
    assert_eq!(prompt_accounts(&v), vec!["job"], "{v}");
}

// ── C6. no journal: the live login's owner; unknown uuid: "?" ──

#[test]
fn c6_empty_journal_credits_live_owner() {
    let fx = Fx::new();
    let t = base();
    fx.transcript("s1", &[
        user(t + 100.0, "secret prompt"),
        reply(t + 105.0, "m1", 10, 0, 0, 1),
        user(t + 700.0, "secret prompt two"),
        reply(t + 705.0, "m2", 7, 0, 0, 1),
    ]);

    let v = fx.json(&["tokens"]);
    assert_eq!(prompt_accounts(&v), vec!["personal", "personal"], "{v}");
    assert_eq!(keys(&v["totals"]), vec!["personal"], "{v}");
    assert_eq!(v["totals"]["personal"]["calls"], 2, "{v}");
}

#[test]
fn c6_unknown_uuid_is_question_mark() {
    let fx = Fx::new();
    let t = base();
    fx.journal(&[(t + 500.0, Some("U1"), "U9", Some("O9"))]);
    fx.transcript("s1", &[
        user(t + 100.0, "secret prompt"),
        reply(t + 105.0, "m1", 10, 0, 0, 1),
        user(t + 700.0, "secret prompt two"),
        reply(t + 705.0, "m2", 7, 0, 0, 1),
    ]);

    let v = fx.json(&["tokens"]);
    assert_eq!(prompt_accounts(&v), vec!["personal", "?"], "{v}");
    assert_eq!(v["totals"]["?"]["calls"], 1, "{v}");
    assert_eq!(v["totals"]["?"]["sent"], 7, "{v}");
    assert_eq!(v["totals"]["personal"]["calls"], 1, "{v}");
}

// ── C7. --hours is clamped; --limit 0 drops the prompt list ──

#[test]
fn c7_hours_clamped_and_limit_zero() {
    let fx = Fx::new();
    let t = base();
    fx.transcript("s1", &[user(t + 100.0, "secret prompt"), reply(t + 105.0, "m1", 10, 0, 0, 1)]);

    let v = fx.json(&["tokens", "--hours", "1000"]);
    assert_eq!(v["hours"].as_f64(), Some(192.0), "{v}");

    let v = fx.json(&["tokens", "--hours", "0.01"]);
    let hours = v["hours"].as_f64().unwrap_or_else(|| panic!("hours not a number: {v}"));
    assert!((hours - 0.1).abs() < 1e-9, "{v}");

    let v = fx.json(&["tokens", "--limit", "0"]);
    assert_eq!(v["prompts"], json!([]), "{v}");
    assert_eq!(v["totals"]["personal"]["calls"], 1, "{v}");
}

// ── C8. JSON keys, key order and values ──

#[test]
fn c8_json_shape() {
    let fx = Fx::new();
    let t = base();
    // Switch to U1 at t+100; m1 is sent 30 s later (uncertain), m2 well after.
    fx.journal(&[(t + 100.0, Some("U2"), "U1", Some("O1"))]);
    fx.transcript("s1", &[
        user(t + 130.0, "secret prompt"),
        reply(t + 135.0, "m1", 2, 10, 0, 2),
        reply(t + 1100.0, "m2", 3, 10, 5, 3),
    ]);

    let v = fx.json(&["tokens"]);
    assert_eq!(keys(&v), vec!["schemaVersion", "hours", "accountsEstimated", "totals", "prompts"], "{v}");
    assert_eq!(v["schemaVersion"], 1, "{v}");
    assert_eq!(v["hours"].as_f64(), Some(24.0), "{v}");
    assert_eq!(v["accountsEstimated"], true, "{v}");

    assert_eq!(keys(&v["totals"]), vec!["personal"], "{v}");
    let total = &v["totals"]["personal"];
    assert_eq!(
        keys(total),
        vec!["sent", "received", "calls", "prompts", "cacheRead", "uncertainCalls", "uncertainSent"],
        "{v}"
    );
    assert_eq!(total, &json!({
        "sent": 30, "received": 5, "calls": 2, "prompts": 1,
        "cacheRead": 20, "uncertainCalls": 1, "uncertainSent": 12
    }), "{v}");

    let rows = prompts(&v);
    assert_eq!(rows.len(), 1, "{v}");
    let row = &rows[0];
    assert_eq!(
        keys(row),
        vec!["ts", "account", "accounts", "project", "calls", "sent", "received", "cacheRead", "peakContext", "models"],
        "{v}"
    );
    let ts = row["ts"].as_str().unwrap_or_else(|| panic!("ts not a string: {v}"));
    assert!(is_rfc3339_seconds_z(ts), "ts {ts:?}");
    assert_eq!(row["account"], "personal", "{v}");
    assert_eq!(keys(&row["accounts"]["personal"]), vec!["calls", "sent", "received"], "{v}");
    assert_eq!(row["accounts"], json!({"personal": {"calls": 2, "sent": 30, "received": 5}}), "{v}");
    assert_eq!(row["project"], "myproject", "{v}");
    assert_eq!(row["calls"], 2, "{v}");
    assert_eq!(row["sent"], 30, "{v}");
    assert_eq!(row["received"], 5, "{v}");
    assert_eq!(row["cacheRead"], 20, "{v}");
    assert_eq!(row["peakContext"], 18, "{v}");
    assert_eq!(row["models"], json!({"claude-opus-5-5": 2}), "{v}");
}

#[test]
fn c8_totals_sorted_by_alias_prompts_oldest_first() {
    let fx = Fx::new();
    let t = base();
    // Before the first switch the live account is its `fromUuid`: work.
    fx.journal(&[(t + 500.0, Some("U2"), "U1", Some("O1"))]);
    fx.transcript("s1", &[
        user(t + 100.0, "secret prompt"),
        reply(t + 105.0, "m1", 10, 0, 0, 1),
        user(t + 700.0, "secret prompt two"),
        reply(t + 705.0, "m2", 7, 0, 0, 1),
    ]);

    let v = fx.json(&["tokens"]);
    assert_eq!(keys(&v["totals"]), vec!["personal", "work"], "{v}");
    assert_eq!(prompt_accounts(&v), vec!["work", "personal"], "{v}");

    let v = fx.json(&["tokens", "--limit", "1"]);
    assert_eq!(prompt_accounts(&v), vec!["personal"], "the last prompt: {v}");
}

// ── C9. text output: header, footer, no private text ──

#[test]
fn c9_text_output() {
    let fx = Fx::new();
    let t = base();
    fx.journal(&[(t + 500.0, Some("U1"), "U2", Some("O2"))]);
    fx.transcript("s1", &[
        user(t + 100.0, "secret prompt"),
        reply(t + 105.0, "m1", 10, 20, 0, 5),
        user(t + 700.0, "secret prompt two"),
        reply(t + 705.0, "m2", 7, 0, 0, 2),
    ]);

    let text = fx.text(&["tokens"]);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.first().map(|l| l.trim_end()), Some(HEADER_24), "{text}");
    assert_eq!(lines.last().map(|l| l.trim()), Some(FOOTER), "{text}");
    assert!(text.contains("personal") && text.contains("work"), "{text}");
    let claude = fx.path("claude").to_string_lossy().into_owned();
    for needle in ["secret prompt", "secret reply", claude.as_str(), &claude.replace('\\', "/")] {
        assert!(!text.contains(needle), "text output contains {needle:?}:\n{text}");
    }

    let text = fx.text(&["tokens", "--hours", "0.5"]);
    assert!(
        text.starts_with("Tokens from this computer's Claude Code logs, last 0.5h ("),
        "{text}"
    );
    let text = fx.text(&["tokens", "--hours", "1000"]);
    assert!(
        text.starts_with("Tokens from this computer's Claude Code logs, last 192h ("),
        "{text}"
    );
}

// ── C10. no projects folder ──

#[test]
fn c10_no_projects_folder() {
    let fx = Fx::new();
    assert!(!fx.path("claude/projects").exists());

    let v = fx.json(&["tokens"]);
    assert_eq!(v["totals"], json!({}), "{v}");
    assert_eq!(v["prompts"], json!([]), "{v}");

    let text = fx.text(&["tokens"]);
    assert!(text.contains(FOOTER), "{text}");
}

// ── C11. `use` appends one journal line ──

#[test]
fn c11_use_appends_journal_line() {
    let fx = Fx::new();
    let before = chrono::Utc::now().timestamp_millis();
    let output = fx.run(&["use", "work"]);
    success(&output);
    let after = chrono::Utc::now().timestamp_millis();

    let path = fx.path("app/switches.jsonl");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("journal {} not written: {e}", path.display()));
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "{text}");
    let entry: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(entry["fromUuid"], "U1", "{entry}");
    assert_eq!(entry["toUuid"], "U2", "{entry}");
    assert_eq!(entry["toOrg"], "O2", "{entry}");
    let ts = entry["ts"].as_i64().unwrap_or_else(|| panic!("ts not an integer: {entry}"));
    assert!(ts >= before - 1000 && ts <= after + 1000, "ts {ts} not in [{before}, {after}]");
}
