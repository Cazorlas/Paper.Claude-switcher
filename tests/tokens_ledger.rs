//! `tokens` part A: the transcript reader and its ledger (port of the reader
//! half of upstream claude-swap `cswap tokens`, ff09e2b + 968186b).
//!
//! Claude Code writes one JSONL transcript per session under
//! `<config home>/projects/<project>/<session>.jsonl`, and one per subagent
//! under `<project>/<session>/subagents/*.jsonl`. The ledger reads them
//! incrementally and counts, per typed prompt, the tokens sent and received.
//! Prompt text, reply text and transcript paths are never kept.
//!
//! API pinned here:
//! - `Ledger::open(app_home, config_home) -> Ledger` loads
//!   `<app_home>/cache/tokens-ledger.json` (never fails; a bad cache is ignored);
//! - `Ledger::refresh(&mut self, now)` reads new transcript bytes and saves the
//!   cache (never fails);
//! - `Ledger::prompts(&self) -> Vec<PromptRow>` returns one row per prompt,
//!   ordered by prompt time, then key.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat};
use claude_switch::tokens::{Ledger, PromptRow};
use serde_json::{Value, json};

const MODEL: &str = "claude-opus-5-5";

// ── time ──

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

/// A fixed recent time in whole seconds, an hour before now.
fn base() -> f64 {
    (now() - 3600.0).floor()
}

fn iso(ts: f64) -> String {
    DateTime::from_timestamp(ts.floor() as i64, 0)
        .unwrap()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}

// ── records ──

fn user_in(ts: f64, text: &str, cwd: &str) -> Value {
    json!({
        "type": "user",
        "timestamp": iso(ts),
        "cwd": cwd,
        "message": {"role": "user", "content": text},
    })
}

fn user(ts: f64, text: &str) -> Value {
    user_in(ts, text, "/x/myproject")
}

fn usage(input: u64, cache_read: u64, cache_write: u64, output: u64) -> Value {
    json!({
        "input_tokens": input,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_write,
        "output_tokens": output,
    })
}

fn reply_with(ts: f64, id: &str, model: &str, usage: Value) -> Value {
    json!({
        "type": "assistant",
        "timestamp": iso(ts),
        "cwd": "/x/myproject",
        "message": {
            "id": id,
            "model": model,
            "role": "assistant",
            "content": [{"type": "text", "text": "secret reply"}],
            "usage": usage,
        },
    })
}

fn reply(ts: f64, id: &str, input: u64, cache_read: u64, cache_write: u64, output: u64) -> Value {
    reply_with(ts, id, MODEL, usage(input, cache_read, cache_write, output))
}

fn line(record: &Value) -> String {
    serde_json::to_string(record).unwrap()
}

// ── fixture: temp config home + temp app home under target/ ──

struct Fx {
    root: tempfile::TempDir,
}

impl Fx {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("tokens-ledger-")
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))
            .unwrap();
        fs::create_dir_all(root.path().join("config")).unwrap();
        fs::create_dir_all(root.path().join("app")).unwrap();
        Self { root }
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    fn cache_file(&self) -> PathBuf {
        self.app().join("cache").join("tokens-ledger.json")
    }

    /// Writes `<config>/projects/<rel>` with one JSON line per record, each
    /// ending in `\n`.
    fn write(&self, rel: &str, records: &[Value]) -> PathBuf {
        let mut text = String::new();
        for record in records {
            text.push_str(&line(record));
            text.push('\n');
        }
        self.write_raw(rel, &text)
    }

    fn write_raw(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.config().join("projects").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn append_raw(&self, path: &Path, text: &str) {
        let mut file = OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn open(&self) -> Ledger {
        Ledger::open(&self.app(), &self.config())
    }

    /// Opens a ledger, refreshes it once and returns its rows.
    fn rows(&self) -> Vec<PromptRow> {
        let mut ledger = self.open();
        ledger.refresh(now());
        ledger.prompts()
    }
}

fn set_mtime(path: &Path, seconds_ago: u64) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago)).unwrap();
}

fn total_calls(rows: &[PromptRow]) -> u64 {
    rows.iter().map(|r| r.calls).sum()
}

fn total_sent(rows: &[PromptRow]) -> u64 {
    rows.iter().map(|r| r.sent).sum()
}

// ── 1. two prompts, per-prompt totals ──

#[test]
fn counts_requests_per_prompt() {
    let fx = Fx::new();
    let t = base();
    fx.write(
        "-x-myproject/sess1.jsonl",
        &[
            json!({"type": "session-owner", "owner": "someone"}),
            user(t - 100.0, "secret prompt"),
            reply(t - 95.0, "m1", 100, 900, 0, 10),
            reply(t - 90.0, "m2", 50, 1000, 50, 20),
            user(t - 50.0, "second prompt"),
            reply(t - 45.0, "m3", 5, 0, 0, 1),
        ],
    );

    let rows = fx.rows();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows.iter().map(|r| r.calls).collect::<Vec<_>>(), vec![2, 1]);

    let first = &rows[0];
    assert_eq!(first.key, "sess1:1");
    assert_eq!(first.sent, 2100);
    assert_eq!(first.received, 30);
    assert_eq!(first.cache_read, 1900);
    assert_eq!(first.peak_context, 1100);
    assert_eq!(first.project, "myproject");
    assert!(close(first.ts, t - 100.0), "ts {}", first.ts);
    assert_eq!(first.models.len(), 1);
    assert_eq!(first.models.get(MODEL), Some(&2));
    assert_eq!(first.sent_ts.len(), 2);

    let second = &rows[1];
    assert_eq!(second.key, "sess1:2");
    assert_eq!(second.sent, 5);
    assert_eq!(second.received, 1);
    assert_eq!(second.peak_context, 5);
}

// ── 2. the same record twice ──

#[test]
fn duplicate_record_counts_once() {
    let fx = Fx::new();
    let t = base();
    let m1 = reply(t - 95.0, "m1", 100, 900, 0, 10);
    fx.write("p/sess1.jsonl", &[user(t - 100.0, "hi"), m1.clone(), m1]);

    let rows = fx.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].calls, 1);
    assert_eq!(rows[0].sent, 1000);
}

// ── 3. tool results and meta records are not prompts ──

#[test]
fn tool_result_and_meta_are_not_prompts() {
    let fx = Fx::new();
    let t = base();
    fx.write(
        "p/sess1.jsonl",
        &[
            user(t - 100.0, "hi"),
            reply(t - 95.0, "m1", 10, 0, 0, 1),
            json!({
                "type": "user",
                "timestamp": iso(t - 94.0),
                "cwd": "/x/myproject",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tu1", "content": "file text"},
                ]},
            }),
            json!({
                "type": "user",
                "isMeta": true,
                "timestamp": iso(t - 93.0),
                "cwd": "/x/myproject",
                "message": {"role": "user", "content": "caveat text"},
            }),
            reply(t - 92.0, "m2", 20, 0, 0, 1),
        ],
    );

    let rows = fx.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].key, "sess1:1");
    assert_eq!(rows[0].calls, 2);
    assert_eq!(rows[0].sent, 30);
}

// ── 4. synthetic replies are not requests ──

#[test]
fn synthetic_model_is_not_a_request() {
    let fx = Fx::new();
    let t = base();
    fx.write(
        "p/sess1.jsonl",
        &[
            user(t - 100.0, "hi"),
            reply_with(t - 95.0, "syn1", "<synthetic>", usage(0, 0, 0, 0)),
            reply_with(t - 94.0, "syn2", "<synthetic>", usage(9, 9, 9, 9)),
        ],
    );

    let rows = fx.rows();
    assert_eq!(total_calls(&rows), 0, "{rows:?}");
    assert_eq!(total_sent(&rows), 0);
}

// ── 5. subagent replies join the parent session's prompt ──

#[test]
fn subagent_reply_joins_parent_prompt() {
    let fx = Fx::new();
    let t = base();
    fx.write("p/sess1.jsonl", &[user(t - 100.0, "hi"), reply(t - 90.0, "m1", 10, 0, 0, 1)]);
    fx.write(
        "p/sess1/subagents/agent-a.jsonl",
        &[user(t - 85.0, "subagent task"), reply(t - 80.0, "m2", 20, 0, 0, 2)],
    );

    let rows = fx.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].key, "sess1:1");
    assert_eq!(rows[0].calls, 2);
    assert_eq!(rows[0].sent, 30);
    assert_eq!(rows[0].received, 3);
}

// ── 6. a half-written last line waits for the next refresh ──

#[test]
fn half_written_line_is_read_later() {
    let fx = Fx::new();
    let t = base();
    let m2 = line(&reply(t - 80.0, "m2", 20, 0, 0, 2));
    let (head, tail) = m2.split_at(m2.len() / 2);
    let path = fx.write("p/sess1.jsonl", &[user(t - 100.0, "hi"), reply(t - 90.0, "m1", 10, 0, 0, 1)]);
    fx.append_raw(&path, head);

    let mut ledger = fx.open();
    ledger.refresh(now());
    let rows = ledger.prompts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].calls, 1);

    fx.append_raw(&path, &format!("{tail}\n"));
    ledger.refresh(now());
    let rows = ledger.prompts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].calls, 2);
    assert_eq!(rows[0].sent, 30);
}

// ── 7. the cache survives a restart ──

#[test]
fn cache_survives_restart() {
    let fx = Fx::new();
    let t = base();
    fx.write("p/sess1.jsonl", &[user(t - 100.0, "hi"), reply(t - 90.0, "m1", 42, 0, 0, 1)]);

    {
        let mut ledger = fx.open();
        ledger.refresh(now());
        assert_eq!(ledger.prompts()[0].sent, 42);
    }
    assert!(fx.cache_file().is_file(), "cache not written at {}", fx.cache_file().display());

    let mut ledger = fx.open();
    let rows = ledger.prompts();
    assert_eq!(rows.len(), 1, "open must load the cache: {rows:?}");
    assert_eq!(rows[0].sent, 42);
    assert_eq!(rows[0].calls, 1);

    ledger.refresh(now());
    let rows = ledger.prompts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].sent, 42, "no new data must not double count");
    assert_eq!(rows[0].calls, 1);
}

// ── 8. the cache holds no text, no paths, no user name ──

#[test]
fn cache_holds_no_private_text() {
    let fx = Fx::new();
    let t = base();
    let home = dirs::home_dir().unwrap();
    let home_text = home.to_string_lossy().into_owned();
    fx.write(
        "-x-secretparent-myproject/sess1.jsonl",
        &[
            user_in(t - 100.0, "secret prompt", "/x/secretparent/myproject"),
            reply(t - 90.0, "m1", 10, 0, 0, 1),
            user_in(t - 50.0, "secret prompt two", &home_text),
            reply(t - 40.0, "m2", 10, 0, 0, 1),
        ],
    );

    let rows = fx.rows();
    assert_eq!(total_calls(&rows), 2);
    assert!(rows.iter().any(|r| r.project == "myproject"));

    let bytes = fs::read(fx.cache_file()).unwrap();
    let cache = String::from_utf8_lossy(&bytes);
    let config_text = fx.config().to_string_lossy().into_owned();
    let config_json = serde_json::to_string(&config_text).unwrap();
    let mut forbidden = vec![
        "secret prompt".to_owned(),
        "secret reply".to_owned(),
        "secretparent".to_owned(),
        config_text.clone(),
        config_json.trim_matches('"').to_owned(),
        config_text.replace('\\', "/"),
        home_text.clone(),
    ];
    if let Some(name) = home.file_name().map(|n| n.to_string_lossy().into_owned()) {
        if name.len() >= 3 {
            forbidden.push(name);
        }
    }
    for needle in forbidden {
        assert!(!cache.contains(&needle), "cache contains {needle:?}");
    }
}

// ── 9. a prompt typed in the home directory is labelled `~` ──

#[test]
fn home_directory_project_is_tilde() {
    let fx = Fx::new();
    let t = base();
    let home = dirs::home_dir().unwrap().to_string_lossy().into_owned();
    fx.write("home/sess1.jsonl", &[user_in(t - 100.0, "hi", &home), reply(t - 90.0, "m1", 10, 0, 0, 1)]);
    if cfg!(windows) {
        fx.write(
            "home2/sess2.jsonl",
            &[user_in(t - 80.0, "hi", &home.to_uppercase()), reply(t - 70.0, "m2", 10, 0, 0, 1)],
        );
    }

    let rows = fx.rows();
    assert!(!rows.is_empty());
    for row in &rows {
        assert_eq!(row.project, "~", "{row:?}");
    }
}

// ── 10. a Windows cwd is split on `\` ──

#[test]
fn windows_cwd_basename() {
    let fx = Fx::new();
    let t = base();
    fx.write(
        "C--Users-x-repo/sess1.jsonl",
        &[user_in(t - 100.0, "hi", r"C:\Users\x\repo"), reply(t - 90.0, "m1", 10, 0, 0, 1)],
    );

    let rows = fx.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].project, "repo");
}

// ── 11. a resumed session copying an old reply counts it once ──

#[test]
fn resumed_copy_counts_once() {
    let fx = Fx::new();
    let t = base();
    let first = user(t - 200.0, "first");
    let m1 = reply(t - 190.0, "m1", 100, 0, 0, 10);
    let old = fx.write("p/sess1.jsonl", &[first.clone(), m1.clone()]);
    set_mtime(&old, 600);
    fx.write(
        "p/sess2.jsonl",
        &[first, m1, user(t - 50.0, "second"), reply(t - 40.0, "m9", 3, 0, 0, 1)],
    );

    let rows = fx.rows();
    assert_eq!(total_calls(&rows), 2, "{rows:?}");
    assert_eq!(total_sent(&rows), 103);
    let sess1 = rows.iter().find(|r| r.key == "sess1:1").expect("sess1:1 row");
    assert_eq!(sess1.calls, 1);
    assert_eq!(sess1.sent, 100);
}

// ── 12. a later record of the same id with more output wins ──

#[test]
fn larger_output_replaces_earlier() {
    let fx = Fx::new();
    let t = base();
    fx.write(
        "p/sess1.jsonl",
        &[
            user(t - 100.0, "hi"),
            reply(t - 95.0, "m1", 100, 0, 0, 10),
            reply(t - 90.0, "m1", 100, 0, 0, 25),
        ],
    );

    let rows = fx.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].calls, 1);
    assert_eq!(rows[0].sent, 100);
    assert_eq!(rows[0].received, 25);
}

// ── 13. records with fields of the wrong type are skipped ──

#[test]
fn bad_records_are_skipped() {
    let t = base();
    let assistant = |message: Value| {
        json!({"type": "assistant", "timestamp": iso(t - 105.0), "cwd": "/x/myproject", "message": message})
    };
    let bad_usage = |usage: Value| {
        assistant(json!({"id": "bad", "model": MODEL, "role": "assistant", "content": [], "usage": usage}))
    };
    let cases: Vec<(&str, Value)> = vec![
        ("message not an object", assistant(json!("text"))),
        (
            "id not a string",
            assistant(json!({"id": 5, "model": MODEL, "usage": usage(3, 0, 0, 3)})),
        ),
        (
            "model not a string",
            assistant(json!({"id": "bad", "model": 5, "usage": usage(3, 0, 0, 3)})),
        ),
        (
            "input_tokens is text",
            bad_usage(json!({"input_tokens": "many", "output_tokens": 3})),
        ),
        (
            "output_tokens is a list",
            bad_usage(json!({"input_tokens": 3, "output_tokens": [5]})),
        ),
        (
            "cache_read_input_tokens negative",
            bad_usage(json!({"input_tokens": 3, "cache_read_input_tokens": -3, "output_tokens": 3})),
        ),
        (
            "output_tokens fractional",
            bad_usage(json!({"input_tokens": 3, "output_tokens": 1.5})),
        ),
        (
            "user message not an object",
            json!({"type": "user", "timestamp": iso(t - 105.0), "cwd": "/x/myproject", "message": "hello"}),
        ),
        (
            "user content block type not a string",
            json!({
                "type": "user",
                "timestamp": iso(t - 105.0),
                "cwd": "/x/myproject",
                "message": {"role": "user", "content": [{"type": 5}, {"type": "text", "text": "hi"}]},
            }),
        ),
    ];

    for (name, bad) in cases {
        let fx = Fx::new();
        let path = fx.write("p/sess1.jsonl", &[]);
        fx.append_raw(&path, "not json at all\n[1, 2, 3]\n\"a string\"\n");
        fx.append_raw(&path, &format!("{}\n", line(&bad)));
        fx.append_raw(
            &path,
            &format!(
                "{}\n{}\n",
                line(&user(t - 100.0, "hi")),
                line(&reply(t - 95.0, "ok", 7, 0, 0, 1))
            ),
        );

        let rows = fx.rows();
        let counted: Vec<&PromptRow> = rows.iter().filter(|r| r.calls > 0).collect();
        assert_eq!(counted.len(), 1, "{name}: {rows:?}");
        assert_eq!(counted[0].key, "sess1:1", "{name}: {rows:?}");
        assert_eq!(counted[0].calls, 1, "{name}");
        assert_eq!(counted[0].sent, 7, "{name}");
    }
}

// ── 14. a directory named *.jsonl is skipped ──

#[test]
fn jsonl_directory_is_skipped() {
    let fx = Fx::new();
    let t = base();
    fs::create_dir_all(fx.config().join("projects").join("p").join("a.jsonl")).unwrap();
    fx.write("p/sess1.jsonl", &[user(t - 100.0, "hi"), reply(t - 90.0, "m1", 10, 0, 0, 1)]);

    let rows = fx.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].calls, 1);
}

// ── 15. no projects folder ──

#[test]
fn no_projects_folder_is_empty() {
    let fx = Fx::new();
    assert!(fx.rows().is_empty());

    let mut missing = Ledger::open(&fx.app(), &fx.root.path().join("no-such-config"));
    missing.refresh(now());
    assert!(missing.prompts().is_empty());
}

// ── 16. a file shorter than its saved offset is read again from 0 ──

#[test]
fn replaced_file_is_reread_without_double_count() {
    let fx = Fx::new();
    let t = base();
    let padding = "x".repeat(3000);
    let path = fx.write(
        "p/sess1.jsonl",
        &[
            user(t - 100.0, &padding),
            reply(t - 95.0, "m1", 100, 0, 0, 1),
            reply(t - 90.0, "m2", 20, 0, 0, 1),
        ],
    );

    let mut ledger = fx.open();
    ledger.refresh(now());
    assert_eq!(total_calls(&ledger.prompts()), 2);

    let before = fs::metadata(&path).unwrap().len();
    fx.write(
        "p/sess1.jsonl",
        &[
            user(t - 100.0, "short"),
            reply(t - 95.0, "m1", 100, 0, 0, 1),
            reply(t - 80.0, "m3", 3, 0, 0, 1),
        ],
    );
    assert!(fs::metadata(&path).unwrap().len() < before);

    ledger.refresh(now());
    let rows = ledger.prompts();
    assert_eq!(total_calls(&rows), 3, "m1 once, m2 kept, m3 new: {rows:?}");
    assert_eq!(total_sent(&rows), 123);
}

// ── 17. send time: the trigger's time within 15 minutes, else the reply's ──

#[test]
fn send_time_uses_trigger_within_window() {
    let fx = Fx::new();
    let t = base();
    let late_prompt = t - 3000.0;
    let late_reply = late_prompt + 1200.0;
    let quick_prompt = t - 1000.0;
    let quick_reply = quick_prompt + 300.0;
    fx.write(
        "p/sess1.jsonl",
        &[
            user(late_prompt, "slow"),
            reply(late_reply, "m1", 10, 0, 0, 1),
            user(quick_prompt, "quick"),
            reply(quick_reply, "m2", 10, 0, 0, 1),
        ],
    );

    let rows = fx.rows();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].sent_ts.len(), 1);
    assert!(close(rows[0].sent_ts[0], late_reply), "20 min gap: {:?}", rows[0].sent_ts);
    assert_eq!(rows[1].sent_ts.len(), 1);
    assert!(close(rows[1].sent_ts[0], quick_prompt), "5 min gap: {:?}", rows[1].sent_ts);
}
