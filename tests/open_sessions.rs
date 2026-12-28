//! `tokens::open_sessions::scan` (rows B1-B9): which main sessions still have
//! a live prompt cache, and how much context a switch makes them resend.

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat};
use claude_switch::tokens::open_sessions::{OpenSessions, scan};
use serde_json::{Value, json};

const MODEL: &str = "claude-opus-5-5";
const MIN: f64 = 60.0;

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64().floor()
}

fn iso(ts: f64) -> String {
    DateTime::from_timestamp(ts as i64, 0).unwrap().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn user(ts: f64, text: &str) -> Value {
    json!({
        "type": "user",
        "isSidechain": false,
        "timestamp": iso(ts),
        "message": {"role": "user", "content": text},
    })
}

fn reply(ts: f64, input: u64, cache_read: u64, cache_write: u64) -> Value {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "timestamp": iso(ts),
        "message": {
            "id": format!("m{ts}"),
            "model": MODEL,
            "role": "assistant",
            "content": [{"type": "text", "text": "reply"}],
            "usage": {
                "input_tokens": input,
                "cache_read_input_tokens": cache_read,
                "cache_creation_input_tokens": cache_write,
                "output_tokens": 77,
            },
        },
    })
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

/// Scans a temp config home holding `projects/<rel>` files with these texts.
fn scan_files(now: f64, files: &[(&str, String)]) -> OpenSessions {
    let home = tempfile::tempdir().unwrap();
    for (rel, text) in files {
        let path = home.path().join("projects").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    scan(home.path(), now)
}

fn open(count: usize, context_tokens: u64) -> OpenSessions {
    OpenSessions { count, context_tokens }
}

#[test]
fn b1_no_projects_folder() {
    assert_eq!(scan_files(now(), &[]), open(0, 0));
}

#[test]
fn b2_context_is_input_plus_cache_read_plus_cache_write() {
    let t = now();
    let text = lines(&[user(t - 11.0 * MIN, "hi"), reply(t - 10.0 * MIN, 10, 100_000, 2000)]);
    assert_eq!(scan_files(t, &[("p/s1.jsonl", text)]), open(1, 102_010));
}

#[test]
fn b3_the_last_reply_counts() {
    let t = now();
    let text = lines(&[reply(t - 10.0 * MIN, 0, 8000, 0), reply(t - 5.0 * MIN, 1000, 3000, 1000)]);
    assert_eq!(scan_files(t, &[("p/s1.jsonl", text)]), open(1, 5000));
}

#[test]
fn b4_an_expired_cache_does_not_count() {
    let t = now();
    let text = lines(&[reply(t - 61.0 * MIN, 0, 7000, 0)]);
    assert_eq!(scan_files(t, &[("p/s1.jsonl", text)]), open(0, 0));
}

#[test]
fn b5_sessions_add_up() {
    let t = now();
    let files = [
        ("p/s1.jsonl", lines(&[reply(t - 10.0 * MIN, 0, 1000, 0)])),
        ("q/s2.jsonl", lines(&[reply(t - 20.0 * MIN, 0, 2000, 0)])),
    ];
    assert_eq!(scan_files(t, &files), open(2, 3000));
}

#[test]
fn b6_only_a_main_chain_reply_of_a_real_model_counts() {
    let t = now();
    let mut sidechain = reply(t - 3.0 * MIN, 0, 9999, 0);
    sidechain["isSidechain"] = json!(true);
    let mut synthetic = reply(t - 2.0 * MIN, 0, 9999, 0);
    synthetic["message"]["model"] = json!("<synthetic>");
    let whole = reply(t - 5.0 * MIN, 0, 9999, 0).to_string();
    let text = format!(
        "{}{}\n{}",
        lines(&[reply(t - 10.0 * MIN, 0, 7000, 0)]),
        &whole[..whole.len() - 5],
        lines(&[user(t - 4.0 * MIN, "hi"), sidechain, synthetic]),
    );
    assert_eq!(scan_files(t, &[("p/s1.jsonl", text)]), open(1, 7000));
}

#[test]
fn b7_a_reply_after_300_kib_of_earlier_lines() {
    let t = now();
    let mut records = vec![user(t - 20.0 * MIN, &"x".repeat(1000)); 320];
    records.push(reply(t - 10.0 * MIN, 0, 7000, 0));
    let text = lines(&records);
    assert!(text.len() > 300 * 1024);
    assert_eq!(scan_files(t, &[("p/s1.jsonl", text)]), open(1, 7000));
}

#[test]
fn b8_subagent_transcripts_do_not_count() {
    let t = now();
    let text = lines(&[reply(t - 10.0 * MIN, 0, 7000, 0)]);
    assert_eq!(scan_files(t, &[("p/s1/subagents/x.jsonl", text)]), open(0, 0));
}

#[test]
fn b9_a_reply_before_one_400_kib_line() {
    let t = now();
    let text = lines(&[
        reply(t - 10.0 * MIN, 0, 7000, 0),
        user(t - 9.0 * MIN, &"x".repeat(400 * 1024)),
    ]);
    assert_eq!(scan_files(t, &[("p/s1.jsonl", text)]), open(1, 7000));
}
