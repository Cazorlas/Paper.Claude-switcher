//! Reading Claude Code transcripts: which files to read, how far, and what a
//! single JSONL record means. Nothing here keeps prompt or reply text; a
//! record is reduced to its time, its project basename and its token counts.

use std::borrow::Cow;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Take};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::DateTime;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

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

pub(crate) fn is_jsonl(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jsonl")
}

pub(crate) fn mtime_of(meta: &fs::Metadata) -> Option<f64> {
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

const READ_BUFFER: usize = 256 * 1024;

/// New complete lines of a file, read one at a time. Memory grows with the
/// longest line, never with the file.
pub(crate) struct Lines {
    reader: BufReader<Take<File>>,
    buf: Vec<u8>,
    /// The offset to resume from next time: just past the last complete line
    /// returned so far.
    pub end: u64,
    /// The file was shorter than the saved offset and is read from 0.
    pub restarted: bool,
}

/// Opens a file at `offset` for reading up to its last `\n` (as long as it
/// was when opened). A file shorter than `offset` was replaced and is read
/// again from 0.
pub(crate) fn open_new(path: &Path, offset: u64) -> io::Result<Lines> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let (start, restarted) = if len < offset { (0, true) } else { (offset, false) };
    file.seek(SeekFrom::Start(start))?;
    let reader = BufReader::with_capacity(READ_BUFFER, file.take(len - start));
    Ok(Lines { reader, buf: Vec::new(), end: start, restarted })
}

impl Lines {
    /// The next non-blank complete line, without its `\n`. `None` at the end
    /// of the file or at a trailing line with no `\n`, which is left for a
    /// later read (`end` stops before it).
    pub fn next_line(&mut self) -> io::Result<Option<&[u8]>> {
        loop {
            self.buf.clear();
            let n = self.reader.read_until(b'\n', &mut self.buf)?;
            if n == 0 || self.buf.last() != Some(&b'\n') {
                return Ok(None);
            }
            self.end += n as u64;
            let len = n - 1;
            if !self.buf[..len].trim_ascii().is_empty() {
                return Ok(Some(&self.buf[..len]));
            }
        }
    }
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
    pub sidechain: bool,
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
///
/// The line is read into small typed records: only `type`, `timestamp`,
/// `cwd`, `isMeta`, `isSidechain` and `message.{content block types, id,
/// model, usage}` are kept; every other value is checked as JSON (strings
/// borrowed or decoded into the parser's reused scratch buffer) and dropped,
/// so prompt, reply and tool text is never allocated. A repeated key keeps
/// its last value, as a full JSON parse would.
pub(crate) fn parse_line(line: &[u8], home: &HomeKey) -> Option<Parsed> {
    if !may_be_record(line) {
        return None;
    }
    let Shape::Obj(record) = serde_json::from_slice::<Shape<Record<'_>>>(line).ok()? else {
        return None;
    };
    let is_user = match record.kind.as_str()? {
        "user" => true,
        "assistant" => false,
        _ => return None,
    };
    let ts = parse_ts(record.timestamp.as_str()?)?;
    let message = match record.message {
        Shape::Null => None,
        Shape::Obj(m) => Some(m),
        Shape::Other => return None,
    };
    let sidechain = record.is_sidechain.is_true();
    let kind = if is_user {
        let plain = !record.is_meta.is_true() && !sidechain;
        Kind::User { typed: user_typed(message.as_ref(), plain)? }
    } else {
        Kind::Assistant { reply: assistant_reply(message)? }
    };
    let project = project_of(record.cwd.as_str(), home);
    Some(Parsed { ts, project, sidechain, kind })
}

/// False only when the line cannot be a user or assistant record: such a
/// record's `type` value appears literally as `"user"` or `"assistant"`,
/// unless the line uses a `\u` escape (the only escape that can spell a
/// letter), so a line with none of the three is skipped without parsing.
fn may_be_record(line: &[u8]) -> bool {
    line.iter().enumerate().any(|(i, &b)| match b {
        b'"' => {
            let rest = &line[i..];
            rest.starts_with(b"\"user\"") || rest.starts_with(b"\"assistant\"")
        }
        b'\\' => line.get(i + 1) == Some(&b'u'),
        _ => false,
    })
}

fn parse_ts(text: &str) -> Option<f64> {
    let dt = DateTime::parse_from_rfc3339(text).ok()?;
    Some(dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9)
}

/// `Some(true)` for a typed prompt, `Some(false)` for another valid user
/// record, `None` for a malformed one. `plain`: neither `isMeta` nor
/// `isSidechain` is `true`.
fn user_typed(message: Option<&Message<'_>>, plain: bool) -> Option<bool> {
    let Some(message) = message else {
        return Some(false);
    };
    let content = &message.content;
    if content.bad_block {
        return None;
    }
    Some(plain && !content.has_tool_result && content.has_input)
}

/// `Some(Some(reply))` for a request, `Some(None)` for another valid
/// assistant record, `None` for a malformed one.
fn assistant_reply(message: Option<Message<'_>>) -> Option<Option<Reply>> {
    let Some(message) = message else {
        return Some(None);
    };
    let id = optional_string(message.id)?;
    let model = optional_string(message.model)?;
    let counts = match message.usage {
        Shape::Null => None,
        Shape::Obj(u) => Some((tokens(u.input)?, tokens(u.cache_read)?, tokens(u.cache_write)?, tokens(u.output)?)),
        Shape::Other => return None,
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
fn optional_string(value: Scalar<'_>) -> Option<Option<String>> {
    match value {
        Scalar::Null => Some(None),
        Scalar::Str(s) => Some(Some(s.into_owned())),
        _ => None,
    }
}

/// A token count: missing or null is 0; otherwise a non-negative integer.
fn tokens(value: Scalar<'_>) -> Option<u64> {
    match value {
        Scalar::Null => Some(0),
        Scalar::Uint(n) => Some(n),
        _ => None,
    }
}

// ---- typed records -------------------------------------------------------

/// A JSON value kept only when it is a small scalar. Missing reads as `Null`;
/// an array or object is checked and dropped as `Other`.
#[derive(Debug, Default)]
enum Scalar<'a> {
    #[default]
    Null,
    Bool(bool),
    /// A non-negative integer (what `Value::as_u64` accepts).
    Uint(u64),
    Str(Cow<'a, str>),
    Other,
}

impl Scalar<'_> {
    fn as_str(&self) -> Option<&str> {
        match self {
            Scalar::Str(s) => Some(s),
            _ => None,
        }
    }

    fn is_true(&self) -> bool {
        matches!(self, Scalar::Bool(true))
    }
}

/// A JSON value of any shape, checked like a full parse (string encoding and
/// escapes, number range) but never stored.
struct Skip;

/// An object read into `T`, `null` (or missing), or any other value.
enum Shape<T> {
    Null,
    Obj(T),
    Other,
}

impl<T> Default for Shape<T> {
    fn default() -> Self {
        Shape::Null
    }
}

/// Object fields read one key at a time; a repeated key overwrites.
trait FromMap<'de>: Default {
    fn field<A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error>;
}

#[derive(Default)]
struct Record<'a> {
    kind: Scalar<'a>,
    timestamp: Scalar<'a>,
    cwd: Scalar<'a>,
    is_meta: Scalar<'a>,
    is_sidechain: Scalar<'a>,
    message: Shape<Message<'a>>,
}

#[derive(Default)]
struct Message<'a> {
    content: Content,
    id: Scalar<'a>,
    model: Scalar<'a>,
    usage: Shape<Usage<'a>>,
}

#[derive(Default)]
struct Usage<'a> {
    input: Scalar<'a>,
    cache_read: Scalar<'a>,
    cache_write: Scalar<'a>,
    output: Scalar<'a>,
}

#[derive(Default)]
struct Block<'a> {
    kind: Scalar<'a>,
}

/// What a user record's `message.content` says, read without keeping text.
/// A string counts as input when not blank; an array is read block by block
/// (non-object blocks ignored); anything else says nothing.
#[derive(Debug, Default)]
struct Content {
    has_input: bool,
    has_tool_result: bool,
    /// A block's `type` is neither missing, null nor a string.
    bad_block: bool,
}

impl<'de> FromMap<'de> for Record<'de> {
    fn field<A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "type" => self.kind = map.next_value()?,
            "timestamp" => self.timestamp = map.next_value()?,
            "cwd" => self.cwd = map.next_value()?,
            "isMeta" => self.is_meta = map.next_value()?,
            "isSidechain" => self.is_sidechain = map.next_value()?,
            "message" => self.message = map.next_value()?,
            _ => {
                map.next_value::<Skip>()?;
            }
        }
        Ok(())
    }
}

impl<'de> FromMap<'de> for Message<'de> {
    fn field<A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "content" => self.content = map.next_value()?,
            "id" => self.id = map.next_value()?,
            "model" => self.model = map.next_value()?,
            "usage" => self.usage = map.next_value()?,
            _ => {
                map.next_value::<Skip>()?;
            }
        }
        Ok(())
    }
}

impl<'de> FromMap<'de> for Usage<'de> {
    fn field<A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "input_tokens" => self.input = map.next_value()?,
            "cache_read_input_tokens" => self.cache_read = map.next_value()?,
            "cache_creation_input_tokens" => self.cache_write = map.next_value()?,
            "output_tokens" => self.output = map.next_value()?,
            _ => {
                map.next_value::<Skip>()?;
            }
        }
        Ok(())
    }
}

impl<'de> FromMap<'de> for Block<'de> {
    fn field<A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        if key == "type" {
            self.kind = map.next_value()?;
        } else {
            map.next_value::<Skip>()?;
        }
        Ok(())
    }
}

/// An object key, borrowed when it has no escapes.
struct Key<'a>(Cow<'a, str>);

impl<'de> Deserialize<'de> for Key<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Key<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object key")
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Borrowed(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(v.to_owned())))
            }
        }
        d.deserialize_str(V)
    }
}

fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<Skip>()?.is_some() {}
    Ok(())
}

fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<Skip, Skip>()?.is_some() {}
    Ok(())
}

impl<'de> Deserialize<'de> for Skip {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Skip;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<Skip, E> {
                Ok(Skip)
            }
            fn visit_none<E>(self) -> Result<Skip, E> {
                Ok(Skip)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Skip, D::Error> {
                Skip::deserialize(d)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Skip, E> {
                Ok(Skip)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Skip, E> {
                Ok(Skip)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Skip, E> {
                Ok(Skip)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Skip, E> {
                Ok(Skip)
            }
            fn visit_str<E>(self, _: &str) -> Result<Skip, E> {
                Ok(Skip)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Skip, A::Error> {
                skip_seq(seq).map(|()| Skip)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Skip, A::Error> {
                skip_map(map).map(|()| Skip)
            }
        }
        d.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for Scalar<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Scalar<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Null)
            }
            fn visit_none<E>(self) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Null)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Scalar<'de>, D::Error> {
                Scalar::deserialize(d)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Scalar<'de>, E> {
                Ok(u64::try_from(v).map_or(Scalar::Other, Scalar::Uint))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Uint(v))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Other)
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Str(Cow::Borrowed(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Str(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Scalar<'de>, E> {
                Ok(Scalar::Str(Cow::Owned(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Scalar<'de>, A::Error> {
                skip_seq(seq).map(|()| Scalar::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Scalar<'de>, A::Error> {
                skip_map(map).map(|()| Scalar::Other)
            }
        }
        d.deserialize_any(V)
    }
}

impl<'de, T: FromMap<'de>> Deserialize<'de> for Shape<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: FromMap<'de>> Visitor<'de> for V<T> {
            type Value = Shape<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<Shape<T>, E> {
                Ok(Shape::Null)
            }
            fn visit_none<E>(self) -> Result<Shape<T>, E> {
                Ok(Shape::Null)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Shape<T>, D::Error> {
                Shape::deserialize(d)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Shape<T>, E> {
                Ok(Shape::Other)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Shape<T>, E> {
                Ok(Shape::Other)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Shape<T>, E> {
                Ok(Shape::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Shape<T>, E> {
                Ok(Shape::Other)
            }
            fn visit_str<E>(self, _: &str) -> Result<Shape<T>, E> {
                Ok(Shape::Other)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Shape<T>, A::Error> {
                skip_seq(seq).map(|()| Shape::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Shape<T>, A::Error> {
                let mut out = T::default();
                while let Some(key) = map.next_key::<Key<'de>>()? {
                    out.field(&key.0, &mut map)?;
                }
                Ok(Shape::Obj(out))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Content;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<Content, E> {
                Ok(Content::default())
            }
            fn visit_none<E>(self) -> Result<Content, E> {
                Ok(Content::default())
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Content, D::Error> {
                Content::deserialize(d)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Content, E> {
                Ok(Content::default())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Content, E> {
                Ok(Content::default())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Content, E> {
                Ok(Content::default())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Content, E> {
                Ok(Content::default())
            }
            fn visit_str<E>(self, v: &str) -> Result<Content, E> {
                Ok(Content { has_input: !v.trim().is_empty(), ..Content::default() })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Content, A::Error> {
                let mut content = Content::default();
                while let Some(block) = seq.next_element::<Shape<Block<'de>>>()? {
                    let Shape::Obj(block) = block else {
                        continue;
                    };
                    match block.kind {
                        Scalar::Null => {}
                        Scalar::Str(kind) => match kind.as_ref() {
                            "tool_result" => content.has_tool_result = true,
                            "text" | "image" => content.has_input = true,
                            _ => {}
                        },
                        _ => content.bad_block = true,
                    }
                }
                Ok(content)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Content, A::Error> {
                skip_map(map).map(|()| Content::default())
            }
        }
        d.deserialize_any(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, Value};
    use std::io::Write as _;

    /// The former full-`Value` parse, kept as the reference for parity.
    fn reference(line: &[u8], home: &HomeKey) -> Option<Parsed> {
        let value: Value = serde_json::from_slice(line).ok()?;
        let obj = value.as_object()?;
        let is_user = match obj.get("type")?.as_str()? {
            "user" => true,
            "assistant" => false,
            _ => return None,
        };
        let ts = parse_ts(obj.get("timestamp")?.as_str()?)?;
        let flag = |k: &str| obj.get(k).and_then(Value::as_bool).unwrap_or(false);
        let message = match obj.get("message") {
            None | Some(Value::Null) => None,
            Some(m) => Some(m.as_object()?),
        };
        let kind = if is_user {
            let typed = match message {
                None => false,
                Some(message) => {
                    let (mut tool, mut input) = (false, false);
                    match message.get("content") {
                        Some(Value::String(t)) => input = !t.trim().is_empty(),
                        Some(Value::Array(blocks)) => {
                            for block in blocks.iter().filter_map(Value::as_object) {
                                match block.get("type") {
                                    None | Some(Value::Null) => {}
                                    Some(Value::String(k)) => match k.as_str() {
                                        "tool_result" => tool = true,
                                        "text" | "image" => input = true,
                                        _ => {}
                                    },
                                    Some(_) => return None,
                                }
                            }
                        }
                        _ => {}
                    }
                    !flag("isMeta") && !flag("isSidechain") && !tool && input
                }
            };
            Kind::User { typed }
        } else {
            Kind::Assistant { reply: reference_reply(message)? }
        };
        let project = project_of(obj.get("cwd").and_then(Value::as_str), home);
        Some(Parsed { ts, project, sidechain: flag("isSidechain"), kind })
    }

    fn reference_reply(message: Option<&Map<String, Value>>) -> Option<Option<Reply>> {
        let Some(message) = message else { return Some(None) };
        let text = |k: &str| match message.get(k) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            Some(_) => None,
        };
        let (id, model) = (text("id")?, text("model")?);
        let counts = match message.get("usage") {
            None | Some(Value::Null) => None,
            Some(Value::Object(u)) => {
                let n = |k: &str| match u.get(k) {
                    None | Some(Value::Null) => Some(0),
                    Some(v) => v.as_u64(),
                };
                Some((
                    n("input_tokens")?,
                    n("cache_read_input_tokens")?,
                    n("cache_creation_input_tokens")?,
                    n("output_tokens")?,
                ))
            }
            Some(_) => return None,
        };
        let (Some(id), Some(model), Some((input, cache_read, cache_write, output))) = (id, model, counts) else {
            return Some(None);
        };
        if model == "<synthetic>" {
            return Some(None);
        }
        Some(Some(Reply { id, model, input, cache_read, cache_write, output }))
    }

    const TS: &str = r#""timestamp":"2026-12-10T01:02:03.500Z""#;

    fn assistant(usage: &str, extra: &str) -> String {
        format!(
            r#"{{"type":"assistant",{TS},"cwd":"/w/proj","message":{{"id":"msg_1","model":"claude-x","usage":{usage}{extra},"content":[{{"type":"text","text":"hi"}}]}}}}"#
        )
    }

    fn user(content: &str, extra: &str) -> String {
        format!(r#"{{"type":"user",{TS},"cwd":"C:\\w\\proj"{extra},"message":{{"role":"user","content":{content}}}}}"#)
    }

    #[test]
    fn typed_parse_matches_full_parse() {
        let home = HomeKey(Some(normalize_dir("/home/me")));
        let good_usage = r#"{"input_tokens":3,"cache_read_input_tokens":4,"cache_creation_input_tokens":5,"output_tokens":6}"#;
        let mut lines: Vec<Vec<u8>> = vec![
            assistant(good_usage, ""),
            assistant(r#"{"input_tokens":"3"}"#, ""),
            assistant(r#"{"input_tokens":5.0}"#, ""),
            assistant(r#"{"output_tokens":-1}"#, ""),
            assistant(r#"{"output_tokens":[1]}"#, ""),
            assistant(r#"{"output_tokens":null}"#, ""),
            assistant("{}", ""),
            assistant("null", ""),
            assistant("[]", ""),
            assistant(r#""x""#, ""),
            assistant(good_usage, r#","id":5"#),
            assistant(good_usage, r#","model":[]"#),
            assistant(good_usage, r#","model":"<synthetic>""#),
            assistant(good_usage, r#","id":null"#),
            assistant(good_usage, r#","usage":{"output_tokens":9}"#),
            user(r#""hello""#, ""),
            user(r#""  \n ""#, ""),
            user(r#"[{"type":"text","text":"a"}]"#, ""),
            user(r#"[{"type":"image"},{"type":"tool_result","content":"x"}]"#, ""),
            user(r#"[{"type":5,"text":"a"}]"#, ""),
            user(r#"[{"type":null},5,null,"s",[1],{"type":"text"}]"#, ""),
            user(r#"{"type":"text"}"#, ""),
            user("7", ""),
            user(r#""hi""#, r#","isMeta":true"#),
            user(r#""hi""#, r#","isMeta":"yes","isSidechain":1"#),
            user(r#""hi""#, r#","isSidechain":true"#),
            user(r#""hi""#, r#","cwd":5"#),
            user(r#""hi""#, r#","cwd":"/home/me/""#),
            user(r#"[{"type":"text","type":5}]"#, ""),
            user(r#"[{"type":5,"type":"text"}]"#, ""),
            user(r#""bad \ud83d surrogate""#, ""),
            user(r#""big 1e999""#, r#","n":1e999"#),
            user(r#""escaped type""#, r#","type":"\u0075ser""#),
            user(r#""dup type""#, r#","type":"system""#),
            format!(r#"{{"type":"user",{TS},"message":"x"}}"#),
            format!(r#"{{"type":"user",{TS},"message":[]}}"#),
            format!(r#"{{"type":"assistant",{TS},"message":[null,null,null,null]}}"#),
            format!(r#"{{"type":"assistant",{TS},"message":null}}"#),
            format!(r#"{{"type":"user",{TS}}}"#),
            format!(r#"{{"type":"system",{TS},"message":{{}}}}"#),
            format!(r#"{{"type":5,{TS}}}"#),
            r#"{"type":"user","message":{"content":"hi"}}"#.to_owned(),
            r#"{"type":"user","timestamp":5,"message":{"content":"hi"}}"#.to_owned(),
            r#"{"type":"user","timestamp":"yesterday","message":{"content":"hi"}}"#.to_owned(),
            r#"["user","2026-12-10T01:02:03Z"]"#.to_owned(),
            "null".to_owned(),
            "not json \"user\"".to_owned(),
            format!(r#"{{"type":"user",{TS}}} trailing"#),
        ]
        .into_iter()
        .map(String::into_bytes)
        .collect();
        let mut bad_utf8 = user(r#""x""#, "").into_bytes();
        let at = bad_utf8.len() - 4;
        bad_utf8[at] = 0xff;
        lines.push(bad_utf8);
        for line in &lines {
            let got = format!("{:?}", parse_line(line, &home));
            let want = format!("{:?}", reference(line, &home));
            assert_eq!(got, want, "line: {}", String::from_utf8_lossy(line));
        }
        let good = parse_line(assistant(good_usage, "").as_bytes(), &home).expect("valid record");
        assert!(matches!(good.kind, Kind::Assistant { reply: Some(Reply { input: 3, output: 6, .. }) }));
        assert_eq!(good.project, "proj");
        assert!(parse_line(user(r#"[{"type":5}]"#, "").as_bytes(), &home).is_none());
        assert!(parse_line(format!(r#"{{"type":"user",{TS},"message":"x"}}"#).as_bytes(), &home).is_none());
    }

    #[test]
    fn large_lines_read_one_at_a_time() {
        let home = HomeKey(None);
        let big = "x".repeat(1 << 20);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut expected = Vec::new();
        for i in 0..6 {
            let line = format!(
                r#"{{"type":"assistant",{TS},"message":{{"id":"m{i}","model":"c","usage":{{"output_tokens":{i}}},"content":[{{"type":"text","text":"{big}\n"}}]}}}}"#
            );
            writeln!(file, "{line}").unwrap();
            writeln!(file, "   ").unwrap();
            expected.push(line);
        }
        file.flush().unwrap();
        let len = file.as_file().metadata().unwrap().len();
        let mut lines = open_new(file.path(), 0).unwrap();
        let mut got = Vec::new();
        while let Some(line) = lines.next_line().unwrap() {
            let parsed = parse_line(line, &home).expect("record");
            let Kind::Assistant { reply: Some(reply) } = parsed.kind else { panic!("not a request") };
            assert_eq!(reply.output, got.len() as u64);
            assert_eq!(line, expected[got.len()].as_bytes());
            got.push(());
        }
        assert_eq!(got.len(), 6);
        assert_eq!(lines.end, len);
        assert!(!lines.restarted);
    }

    #[test]
    fn trailing_partial_line_is_left_for_later() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"one\n\ntwo\nthr").unwrap();
        file.flush().unwrap();
        let mut lines = open_new(file.path(), 0).unwrap();
        assert_eq!(lines.next_line().unwrap(), Some(&b"one"[..]));
        assert_eq!(lines.next_line().unwrap(), Some(&b"two"[..]));
        assert_eq!(lines.next_line().unwrap(), None);
        assert_eq!(lines.end, 9);
        drop(lines);

        file.write_all(b"ee\n").unwrap();
        file.flush().unwrap();
        let mut lines = open_new(file.path(), 9).unwrap();
        assert_eq!(lines.next_line().unwrap(), Some(&b"three"[..]));
        assert_eq!(lines.next_line().unwrap(), None);
        assert_eq!(lines.end, 15);

        let lines = open_new(file.path(), 100).unwrap();
        assert!(lines.restarted);
        assert_eq!(lines.end, 0);
    }
}
