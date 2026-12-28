//! Open Claude Code sessions whose prompt cache a switch would waste.

use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::Path;

use super::transcript::{self, HomeKey, Kind};

/// Past this age of its last reply a session's prompt cache has expired.
const CACHE_SECS: f64 = 3600.0;
/// How much of a transcript's end is read, retried in this order.
const TAILS: [u64; 3] = [256 * 1024, 1024 * 1024, 4 * 1024 * 1024];

/// Sessions active in the last hour and the context they would resend.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OpenSessions {
    pub count: usize,
    pub context_tokens: u64,
}

/// Counts the main sessions under `<config_home>/projects`. Never fails.
pub fn scan(config_home: &Path, now: f64) -> OpenSessions {
    scan_while(config_home, now, || true)
}

/// `scan`, ended early (with a partial result) once `wanted` says false; it is
/// asked before each transcript.
pub(crate) fn scan_while(config_home: &Path, now: f64, wanted: impl Fn() -> bool) -> OpenSessions {
    let since = now - CACHE_SECS;
    let home = HomeKey::current();
    let mut open = OpenSessions::default();
    let Ok(projects) = fs::read_dir(config_home.join("projects")) else {
        return open;
    };
    for project in projects.flatten() {
        let Ok(items) = fs::read_dir(project.path()) else {
            continue;
        };
        for item in items.flatten() {
            let path = item.path();
            if !transcript::is_jsonl(&path) {
                continue;
            }
            if !wanted() {
                return open;
            }
            // From the directory listing: on Windows this opens no file.
            let recent = item
                .metadata()
                .is_ok_and(|meta| meta.is_file() && transcript::mtime_of(&meta).is_some_and(|m| m >= since));
            if !recent {
                continue;
            }
            if let Ok(Some((ts, context))) = last_reply(&path, &home)
                && ts >= since
            {
                open.count += 1;
                open.context_tokens = open.context_tokens.saturating_add(context);
            }
        }
    }
    open
}

/// Time and context of the last main-chain reply near the end of a transcript.
fn last_reply(path: &Path, home: &HomeKey) -> io::Result<Option<(f64, u64)>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut buf = Vec::new();
    for tail in TAILS {
        let start = len.saturating_sub(tail);
        file.seek(SeekFrom::Start(start))?;
        buf.clear();
        file.by_ref().take(tail).read_to_end(&mut buf)?;
        let mut lines = buf.as_slice();
        if start > 0 {
            // The first line is cut.
            let cut = lines.iter().position(|b| *b == b'\n').unwrap_or(lines.len());
            lines = &lines[cut..];
        }
        let reply = lines.rsplit(|b| *b == b'\n').find_map(|line| {
            let record = transcript::parse_line(line, home).filter(|record| !record.sidechain)?;
            let Kind::Assistant { reply: Some(reply) } = record.kind else {
                return None;
            };
            let context = reply.input.saturating_add(reply.cache_read).saturating_add(reply.cache_write);
            Some((record.ts, context))
        });
        if reply.is_some() || start == 0 {
            return Ok(reply);
        }
    }
    Ok(None)
}
