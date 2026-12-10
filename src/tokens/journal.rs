//! Switch journal: `<app home>/switches.jsonl`, one line per account switch
//! `{"ts":<ms>,"fromUuid":<str|null>,"toUuid":<str>,"toOrg":<str|null>}`.
//! It lets `tokens` credit each request to the account that was live when it
//! was sent. Only account and organization ids are kept, never a token.

use std::fs;
use std::io::Write as _;
use std::path::Path;

use serde_json::{Value, json};

const FILE: &str = "switches.jsonl";
/// Past this size the journal is rewritten without old entries.
const MAX_BYTES: u64 = 256 * 1024;
const KEEP_MS: i64 = 8 * 86_400_000;
/// A request sent less than this after a switch may belong to either account.
const UNCERTAIN_SECS: f64 = 60.0;

/// One switch, `ts` in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Switch {
    pub ts: f64,
    pub from_uuid: Option<String>,
    pub to_uuid: String,
    pub to_org: Option<String>,
}

/// Appends one switch. Best effort: never fails and never panics; errors are
/// logged at debug level.
pub fn append(app_home: &Path, from_uuid: Option<&str>, to_uuid: &str, to_org: Option<&str>, ts_ms: i64) {
    let path = app_home.join(FILE);
    let line = json!({"ts": ts_ms, "fromUuid": from_uuid, "toUuid": to_uuid, "toOrg": to_org});
    let result = (|| -> std::io::Result<()> {
        fs::create_dir_all(app_home)?;
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
        file.write_all(format!("{line}\n").as_bytes())?;
        file.flush()
    })();
    if let Err(err) = result {
        tracing::debug!("tokens: switch journal not written: {}", err.kind());
        return;
    }
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        if let Err(err) = trim(app_home, &path, ts_ms - KEEP_MS) {
            tracing::debug!("tokens: switch journal not trimmed: {}", err.kind());
        }
    }
}

/// Rewrites the journal (temp file + rename) without entries older than
/// `cutoff_ms` and without unreadable lines.
fn trim(dir: &Path, path: &Path, cutoff_ms: i64) -> std::io::Result<()> {
    let text = fs::read_to_string(path)?;
    let mut kept = String::new();
    for line in text.lines() {
        let ts = serde_json::from_str::<Value>(line).ok().and_then(|v| v.get("ts").and_then(Value::as_f64));
        if ts.is_some_and(|ts| ts >= cutoff_ms as f64) {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(kept.as_bytes())?;
    tmp.flush()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// All switches, sorted by time. A missing file is empty; bad lines are skipped.
pub fn read(app_home: &Path) -> Vec<Switch> {
    let Ok(text) = fs::read_to_string(app_home.join(FILE)) else {
        return Vec::new();
    };
    let mut switches: Vec<Switch> = text.lines().filter_map(parse_line).collect();
    switches.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    switches
}

fn parse_line(line: &str) -> Option<Switch> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(Switch {
        ts: object.get("ts")?.as_f64()? / 1000.0,
        from_uuid: text("fromUuid"),
        to_uuid: text("toUuid")?,
        to_org: text("toOrg"),
    })
}

/// The account live at `ts`: the target of the last switch at or before it,
/// or, before the first switch, the account that switch left.
pub fn account_at(switches: &[Switch], ts: f64) -> Option<String> {
    let upto = switches.partition_point(|s| s.ts <= ts);
    match upto.checked_sub(1) {
        Some(i) => Some(switches[i].to_uuid.clone()),
        None => switches.first()?.from_uuid.clone(),
    }
}

/// True when `ts` falls less than 60 s after a switch.
pub fn just_after_switch(switches: &[Switch], ts: f64) -> bool {
    switches.iter().any(|s| (0.0..UNCERTAIN_SECS).contains(&(ts - s.ts)))
}
