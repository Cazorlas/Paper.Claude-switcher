//! Reading Claude Code transcripts: which files to read, how far, and what a
//! single JSONL record means. Nothing here keeps prompt or reply text; a
//! record is reduced to its time, its project basename and its token counts.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::DateTime;
use serde_json::{Map, Value};

/// One transcript file found under `<config home>/projects`.
#[derive(Debug, Clone)]
pub(crate) struct TranscriptFile {
    pub path: PathBuf,
    /// Session id: the file stem of a main transcript, the grandparent folder
    /// name of a subagent transcript.
    pub session: String,
    pub subagent: bool,
    pub mtime: f64,
}

/// Lists main and subagent transcripts modified at or after `cutoff`, each
/// group ordered oldest mtime first, then path. A missing `projects` folder
/// gives two empty lists.
pub(crate) fn list(projects: &Path, cutoff: f64) -> (Vec<TranscriptFile>, Vec<TranscriptFile>) {
    let mut mains = Vec::new();
    let mut subs = Vec::new();
    let Ok(project_dirs) = fs::read_dir(projects) else {
        return (mains, subs);
    };
    for project in project_dirs.flatten() {
        let project_path = project.path();
        if !project_path.is_dir() {
            continue;
        }
        let Ok(items) = fs::read_dir(&project_path) else {
            continue;
        };
        for item in items.flatten() {
            let path = item.path();
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.is_file() {
                if !is_jsonl(&path) {
                    continue;
                }
                let Some(session) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                    continue;
                };
                if let Some(mtime) = mtime_of(&meta).filter(|m| *m >= cutoff) {
                    mains.push(TranscriptFile { path, session, subagent: false, mtime });
                }
            } else if meta.is_dir() {
                let Some(session) = path.file_name().map(|s| s.to_string_lossy().into_owned()) else {
                    continue;
                };
                let Ok(agents) = fs::read_dir(path.join("subagents")) else {
                    continue;
                };
                for agent in agents.flatten() {
                    let agent_path = agent.path();
                    if !is_jsonl(&agent_path) {
                        continue;
                    }
                    let Ok(agent_meta) = fs::metadata(&agent_path) else {
                        continue;
                    };
                    if !agent_meta.is_file() {
                        continue;
                    }
                    if let Some(mtime) = mtime_of(&agent_meta).filter(|m| *m >= cutoff) {
                        subs.push(TranscriptFile {
                            path: agent_path,
                            session: session.clone(),
                            subagent: true,
                            mtime,
                        });
                    }
                }
            }
        }
    }
    let order = |a: &TranscriptFile, b: &TranscriptFile| a.mtime.total_cmp(&b.mtime).then_with(|| a.path.cmp(&b.path));
    mains.sort_by(order);
    subs.sort_by(order);
    (mains, subs)
}

fn is_jsonl(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jsonl")
}

fn mtime_of(meta: &fs::Metadata) -> Option<f64> {
    let modified = meta.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs_f64())
}

/// FNV-1a 64 of the path string, as 16 hex digits. The cache keys file state
/// by this, never by the path itself.
pub(crate) fn path_hash(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// New complete lines of a file.
pub(crate) struct Chunk {
    /// Bytes from the read start up to and including the last `\n`.
    pub data: Vec<u8>,
    /// The offset to resume from next time.
    pub end: u64,
    /// The file was shorter than the saved offset and was read from 0.
    pub restarted: bool,
}

impl Chunk {
    pub fn lines(&self) -> impl Iterator<Item = &[u8]> {
        self.data.split(|b| *b == b'\n').filter(|l| !l.trim_ascii().is_empty())
    }
}

/// Reads a file from `offset` up to its last `\n`. A file shorter than
/// `offset` was replaced and is read again from 0.
pub(crate) fn read_new(path: &Path, offset: u64) -> io::Result<Chunk> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let (start, restarted) = if len < offset { (0, true) } else { (offset, false) };
    file.seek(SeekFrom::Start(start))?;
    let mut data = Vec::new();
    file.take(len - start).read_to_end(&mut data)?;
    let keep = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    data.truncate(keep);
    Ok(Chunk { data, end: start + keep as u64, restarted })
}

/// The home directory in the form `cwd` values are compared in.
#[derive(Debug, Clone)]
pub(crate) struct HomeKey(Option<String>);

impl HomeKey {
    pub fn current() -> Self {
        Self(dirs::home_dir().map(|h| normalize_dir(&h.to_string_lossy())))
    }

    fn matches(&self, cwd: &str) -> bool {
        self.0.as_deref().is_some_and(|home| normalize_dir(cwd) == home)
    }
}

fn normalize_dir(dir: &str) -> String {
    let trimmed = dir.trim_end_matches(['/', '\\']);
    let trimmed = if trimmed.is_empty() { dir } else { trimmed };
    if cfg!(windows) {
        trimmed.replace('/', "\\").to_lowercase()
    } else {
        trimmed.to_owned()
    }
}

/// Project label of a `cwd`: `~` for the home directory, else its basename
/// (split on both `/` and `\`), `""` when missing.
pub(crate) fn project_of(cwd: Option<&str>, home: &HomeKey) -> String {
    let Some(cwd) = cwd else {
        return String::new();
    };
    if home.matches(cwd) {
        return "~".to_owned();
    }
    cwd.split(['/', '\\']).filter(|s| !s.is_empty()).next_back().unwrap_or("").to_owned()
}

/// One usable transcript record.
#[derive(Debug)]
pub(crate) struct Parsed {
    pub ts: f64,
    pub project: String,
    pub kind: Kind,
}

#[derive(Debug)]
pub(crate) enum Kind {
    /// `typed` ignores the file kind; a subagent file never has prompts.
    User { typed: bool },
    /// `reply` is `None` for an assistant record that is not a request.
    Assistant { reply: Option<Reply> },
}

#[derive(Debug)]
pub(crate) struct Reply {
    pub id: String,
    pub model: String,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// Parses one JSONL line. `None` means skip it entirely: not JSON, not an
/// object, not a user/assistant record, no parseable timestamp, or a field of
/// the wrong type.
pub(crate) fn parse_line(line: &[u8], home: &HomeKey) -> Option<Parsed> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let obj = value.as_object()?;
    let is_user = match obj.get("type")?.as_str()? {
        "user" => true,
        "assistant" => false,
        _ => return None,
    };
    let ts = parse_ts(obj.get("timestamp")?)?;
    let kind = if is_user {
        Kind::User { typed: user_typed(obj)? }
    } else {
        Kind::Assistant { reply: assistant_reply(obj)? }
    };
    let project = project_of(obj.get("cwd").and_then(Value::as_str), home);
    Some(Parsed { ts, project, kind })
}

fn parse_ts(value: &Value) -> Option<f64> {
    let dt = DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
    Some(dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9)
}

fn flag(obj: &Map<String, Value>, key: &str) -> bool {
    obj.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// `Some(true)` for a typed prompt, `Some(false)` for another valid user
/// record, `None` for a malformed one.
fn user_typed(obj: &Map<String, Value>) -> Option<bool> {
    let message = match obj.get("message") {
        None | Some(Value::Null) => return Some(false),
        Some(m) => m.as_object()?,
    };
    let mut has_tool_result = false;
    let mut has_input = false;
    match message.get("content") {
        Some(Value::String(text)) => has_input = !text.trim().is_empty(),
        Some(Value::Array(blocks)) => {
            for block in blocks {
                let Some(block) = block.as_object() else {
                    continue;
                };
                match block.get("type") {
                    None | Some(Value::Null) => {}
                    Some(Value::String(kind)) => match kind.as_str() {
                        "tool_result" => has_tool_result = true,
                        "text" | "image" => has_input = true,
                        _ => {}
                    },
                    Some(_) => return None,
                }
            }
        }
        _ => {}
    }
    Some(!flag(obj, "isMeta") && !flag(obj, "isSidechain") && !has_tool_result && has_input)
}

/// `Some(Some(reply))` for a request, `Some(None)` for another valid
/// assistant record, `None` for a malformed one.
fn assistant_reply(obj: &Map<String, Value>) -> Option<Option<Reply>> {
    let message = match obj.get("message") {
        None | Some(Value::Null) => return Some(None),
        Some(m) => m.as_object()?,
    };
    let id = optional_string(message.get("id"))?;
    let model = optional_string(message.get("model"))?;
    let usage = match message.get("usage") {
        None | Some(Value::Null) => None,
        Some(Value::Object(u)) => Some(u),
        Some(_) => return None,
    };
    let counts = match usage {
        Some(u) => Some((
            tokens(u, "input_tokens")?,
            tokens(u, "cache_read_input_tokens")?,
            tokens(u, "cache_creation_input_tokens")?,
            tokens(u, "output_tokens")?,
        )),
        None => None,
    };
    let (Some(id), Some(model), Some((input, cache_read, cache_write, output))) = (id, model, counts) else {
        return Some(None);
    };
    if model == "<synthetic>" {
        return Some(None);
    }
    Some(Some(Reply { id, model, input, cache_read, cache_write, output }))
}

/// `Some(None)` when missing or null, `Some(Some(s))` for a string, `None`
/// for any other type.
fn optional_string(value: Option<&Value>) -> Option<Option<String>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => None,
    }
}

/// A token count: missing or null is 0; otherwise a non-negative integer.
fn tokens(usage: &Map<String, Value>, key: &str) -> Option<u64> {
    match usage.get(key) {
        None | Some(Value::Null) => Some(0),
        Some(v) => v.as_u64(),
    }
}
