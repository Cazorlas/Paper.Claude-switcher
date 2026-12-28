//! Token ledger: reads Claude Code's local transcripts
//! (`<config home>/projects/**/*.jsonl`) incrementally and counts, per typed
//! prompt, the tokens sent and received.
//!
//! Privacy: prompt text, reply text and transcript paths are never kept or
//! printed. The cache (`<app home>/cache/tokens-ledger.json`) holds only
//! numbers, path hashes, session ids, message ids, model ids and project
//! basenames.

pub mod journal;
pub mod open_sessions;
pub mod report;
mod transcript;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use transcript::{HomeKey, Kind, Parsed, TranscriptFile};

const CACHE_VERSION: u32 = 1;
const CACHE_FILE: &str = "tokens-ledger.json";
/// Data and files older than this, before `now`, are dropped / skipped.
const KEEP_SECS: f64 = 8.0 * 86_400.0;
/// A request's send time is its trigger's time when the gap is at most this.
const SEND_WINDOW_SECS: f64 = 900.0;
/// During `refresh`, the cache is saved after about this many bytes read.
const SAVE_EVERY_BYTES: u64 = 256 * 1024 * 1024;

/// One typed prompt and the requests it caused.
#[derive(Debug, Clone)]
pub struct PromptRow {
    pub key: String,
    pub ts: f64,
    pub project: String,
    pub calls: u64,
    pub sent: u64,
    pub received: u64,
    pub cache_read: u64,
    pub peak_context: u64,
    pub models: BTreeMap<String, u64>,
    /// One entry per request of the row: the request's send time.
    pub sent_ts: Vec<f64>,
}

/// One request (one model reply) and the prompt it belongs to.
#[derive(Debug, Clone)]
pub struct RequestRow {
    /// The `PromptRow::key` of its prompt.
    pub prompt: String,
    /// Reply time.
    pub ts: f64,
    pub sent_ts: f64,
    pub model: String,
    /// input + cache read + cache write.
    pub sent: u64,
    /// output.
    pub received: u64,
    pub cache_read: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    version: u32,
    /// Keyed by `transcript::path_hash`, never by the path.
    files: BTreeMap<String, FileState>,
    /// Keyed by `"<session>:<n>"`.
    prompts: BTreeMap<String, PromptMeta>,
    /// Keyed by message id.
    requests: BTreeMap<String, RequestEntry>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct FileState {
    offset: u64,
    prompts: u64,
    last_prompt: Option<String>,
    prev_ts: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PromptMeta {
    session: String,
    n: u64,
    ts: f64,
    project: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RequestEntry {
    prompt: String,
    /// Reply time.
    ts: f64,
    sent_ts: f64,
    model: String,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
}

impl RequestEntry {
    fn sent(&self) -> u64 {
        self.input.saturating_add(self.cache_read).saturating_add(self.cache_write)
    }
}

/// Typed prompts of each session, sorted by (time, n), for placing subagent
/// requests.
type SessionIndex = HashMap<String, Vec<(f64, u64, String)>>;

pub struct Ledger {
    cache_path: PathBuf,
    config_home: PathBuf,
    state: State,
}

impl Ledger {
    /// Loads `<app_home>/cache/tokens-ledger.json`. Never fails: a missing,
    /// damaged or wrong-version cache is ignored and rebuilt on refresh.
    pub fn open(app_home: &Path, config_home: &Path) -> Ledger {
        let cache_path = app_home.join("cache").join(CACHE_FILE);
        let state = fs::read(&cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok())
            .filter(|s| s.version == CACHE_VERSION)
            .unwrap_or_else(|| State { version: CACHE_VERSION, ..State::default() });
        Ledger { cache_path, config_home: config_home.to_path_buf(), state }
    }

    /// Reads new transcript bytes, drops data older than 8 days before `now`
    /// and saves the cache. Never fails.
    pub fn refresh(&mut self, now: f64) {
        let cutoff = now - KEEP_SECS;
        let home = HomeKey::current();
        let (mains, subs) = transcript::list(&self.config_home.join("projects"), cutoff);
        let mut seen = HashSet::new();
        let mut unsaved = 0;
        for file in &mains {
            seen.insert(self.read_file(file, &home, None, &mut unsaved));
        }
        let index = self.session_index();
        for file in &subs {
            seen.insert(self.read_file(file, &home, Some(&index), &mut unsaved));
        }
        self.state.files.retain(|key, _| seen.contains(key));
        self.prune(cutoff);
        self.save();
    }

    /// One row per prompt, ordered by prompt time, then key.
    pub fn prompts(&self) -> Vec<PromptRow> {
        let mut rows: BTreeMap<&str, PromptRow> = BTreeMap::new();
        for (key, meta) in &self.state.prompts {
            rows.insert(key, empty_row(key, meta.ts, &meta.project));
        }
        for request in self.state.requests.values() {
            let row = rows
                .entry(&request.prompt)
                .or_insert_with(|| empty_row(&request.prompt, request.sent_ts, ""));
            if !self.state.prompts.contains_key(&request.prompt) && request.sent_ts < row.ts {
                row.ts = request.sent_ts;
            }
            let sent = request.sent();
            row.calls += 1;
            row.sent = row.sent.saturating_add(sent);
            row.received = row.received.saturating_add(request.output);
            row.cache_read = row.cache_read.saturating_add(request.cache_read);
            row.peak_context = row.peak_context.max(sent);
            *row.models.entry(request.model.clone()).or_insert(0) += 1;
            row.sent_ts.push(request.sent_ts);
        }
        let mut rows: Vec<PromptRow> = rows.into_values().collect();
        for row in &mut rows {
            row.sent_ts.sort_by(f64::total_cmp);
        }
        rows.sort_by(|a, b| a.ts.total_cmp(&b.ts).then_with(|| a.key.cmp(&b.key)));
        rows
    }

    /// Every request, ordered by send time, then reply time, then prompt.
    pub fn requests(&self) -> Vec<RequestRow> {
        let mut rows: Vec<RequestRow> = self
            .state
            .requests
            .values()
            .map(|r| RequestRow {
                prompt: r.prompt.clone(),
                ts: r.ts,
                sent_ts: r.sent_ts,
                model: r.model.clone(),
                sent: r.sent(),
                received: r.output,
                cache_read: r.cache_read,
            })
            .collect();
        rows.sort_by(|a, b| {
            a.sent_ts.total_cmp(&b.sent_ts).then(a.ts.total_cmp(&b.ts)).then_with(|| a.prompt.cmp(&b.prompt))
        });
        rows
    }

    /// Reads one file's new lines, one at a time; returns its state key.
    /// `unsaved` counts bytes read since the cache was last saved: past
    /// `SAVE_EVERY_BYTES` the cache is saved mid-run, so an interrupted first
    /// run keeps what it read.
    fn read_file(
        &mut self,
        file: &TranscriptFile,
        home: &HomeKey,
        index: Option<&SessionIndex>,
        unsaved: &mut u64,
    ) -> String {
        let key = transcript::path_hash(&file.path);
        let mut state = self.state.files.get(&key).cloned().unwrap_or_default();
        let mut lines = match transcript::open_new(&file.path, state.offset) {
            Ok(lines) => lines,
            Err(err) => {
                tracing::debug!("tokens: transcript {key} unreadable: {}", err.kind());
                return key;
            }
        };
        if lines.restarted {
            state = FileState::default();
        }
        let mut last_end = lines.end;
        loop {
            match lines.next_line() {
                Ok(Some(line)) => {
                    if let Some(record) = transcript::parse_line(line, home) {
                        self.apply(file, &mut state, record, index);
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::debug!("tokens: transcript {key} read stopped: {}", err.kind());
                    break;
                }
            }
            *unsaved += lines.end - last_end;
            last_end = lines.end;
            if *unsaved >= SAVE_EVERY_BYTES {
                state.offset = lines.end;
                self.state.files.insert(key.clone(), state.clone());
                self.save();
                *unsaved = 0;
            }
        }
        state.offset = lines.end;
        self.state.files.insert(key.clone(), state);
        key
    }

    fn apply(&mut self, file: &TranscriptFile, state: &mut FileState, record: Parsed, index: Option<&SessionIndex>) {
        let ts = record.ts;
        let prev = state.prev_ts.replace(ts);
        match record.kind {
            Kind::User { typed: true } if !file.subagent => {
                state.prompts += 1;
                let key = format!("{}:{}", file.session, state.prompts);
                self.state.prompts.insert(
                    key.clone(),
                    PromptMeta { session: file.session.clone(), n: state.prompts, ts, project: record.project },
                );
                state.last_prompt = Some(key);
            }
            Kind::Assistant { reply: Some(reply) } => {
                if let Some(existing) = self.state.requests.get_mut(&reply.id) {
                    if reply.output > existing.output {
                        existing.input = reply.input;
                        existing.cache_read = reply.cache_read;
                        existing.cache_write = reply.cache_write;
                        existing.output = reply.output;
                    }
                    return;
                }
                let sent_ts = match prev {
                    Some(p) if (0.0..=SEND_WINDOW_SECS).contains(&(ts - p)) => p,
                    _ => ts,
                };
                let prompt = if file.subagent {
                    index.and_then(|ix| prompt_at(ix, &file.session, ts))
                } else {
                    state.last_prompt.clone()
                };
                let prompt = prompt.unwrap_or_else(|| {
                    let key = format!("{}:0", file.session);
                    self.state.prompts.entry(key.clone()).or_insert_with(|| PromptMeta {
                        session: file.session.clone(),
                        n: 0,
                        ts: sent_ts,
                        project: record.project.clone(),
                    });
                    key
                });
                self.state.requests.insert(
                    reply.id,
                    RequestEntry {
                        prompt,
                        ts,
                        sent_ts,
                        model: reply.model,
                        input: reply.input,
                        cache_read: reply.cache_read,
                        cache_write: reply.cache_write,
                        output: reply.output,
                    },
                );
            }
            _ => {}
        }
    }

    fn session_index(&self) -> SessionIndex {
        let mut index = SessionIndex::new();
        for (key, meta) in &self.state.prompts {
            if meta.n > 0 {
                index.entry(meta.session.clone()).or_default().push((meta.ts, meta.n, key.clone()));
            }
        }
        for prompts in index.values_mut() {
            prompts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        }
        index
    }

    fn prune(&mut self, cutoff: f64) {
        self.state.requests.retain(|_, r| r.ts >= cutoff);
        let mut used: HashSet<String> = self.state.requests.values().map(|r| r.prompt.clone()).collect();
        used.extend(self.state.files.values().filter_map(|f| f.last_prompt.clone()));
        self.state.prompts.retain(|key, p| p.ts >= cutoff || used.contains(key));
    }

    /// Writes the cache atomically (temp file + rename). Failures are logged
    /// and otherwise ignored.
    fn save(&self) {
        let Some(dir) = self.cache_path.parent() else {
            return;
        };
        let result = (|| -> std::io::Result<()> {
            fs::create_dir_all(dir)?;
            let bytes = serde_json::to_vec(&self.state).map_err(std::io::Error::other)?;
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(&bytes)?;
            tmp.flush()?;
            tmp.persist(&self.cache_path).map_err(|e| e.error)?;
            Ok(())
        })();
        if let Err(err) = result {
            tracing::debug!("tokens: cache not saved: {}", err.kind());
        }
    }
}

fn empty_row(key: &str, ts: f64, project: &str) -> PromptRow {
    PromptRow {
        key: key.to_owned(),
        ts,
        project: project.to_owned(),
        calls: 0,
        sent: 0,
        received: 0,
        cache_read: 0,
        peak_context: 0,
        models: BTreeMap::new(),
        sent_ts: Vec::new(),
    }
}

/// The latest typed prompt of `session` at or before `ts`.
fn prompt_at(index: &SessionIndex, session: &str, ts: f64) -> Option<String> {
    let prompts = index.get(session)?;
    let upto = prompts.partition_point(|p| p.0 <= ts);
    upto.checked_sub(1).map(|i| prompts[i].2.clone())
}
