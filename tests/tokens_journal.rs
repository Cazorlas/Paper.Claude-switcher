//! `tokens` part B, library half: the switch journal and the report helpers
//! (port of upstream claude-swap `cswap tokens`, ff09e2b + 968186b).
//!
//! API pinned here:
//! - `journal::append(app_home, from_uuid, to_uuid, to_org, ts_ms)` writes one
//!   JSON line `{"ts":<ms>,"fromUuid":<str|null>,"toUuid":<str>,"toOrg":<str|null>}`
//!   to `<app_home>/switches.jsonl` (best effort, creates the folder);
//! - `journal::read(app_home) -> Vec<Switch>` sorted by ts (seconds), bad lines
//!   skipped, missing file -> empty;
//! - `journal::account_at(switches, ts) -> Option<String>`;
//! - `journal::just_after_switch(switches, ts) -> bool` (`0 <= ts - switch.ts < 60`);
//! - `report::human(n)` and `report::short_model(id)`.

use std::fs;
use std::path::{Path, PathBuf};

use claude_switch::tokens::journal::{self, Switch};
use claude_switch::tokens::report::{human, short_model};
use serde_json::Value;

// ── fixture: temp app home under target/ ──

struct Fx {
    root: tempfile::TempDir,
}

impl Fx {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("tokens-journal-")
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))
            .unwrap();
        Self { root }
    }

    /// An app home that does not exist yet: `append` must create it.
    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    fn journal_file(&self) -> PathBuf {
        self.app().join("switches.jsonl")
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}

fn switch(ts: f64, from: Option<&str>, to: &str) -> Switch {
    Switch { ts, from_uuid: from.map(str::to_owned), to_uuid: to.to_owned(), to_org: None }
}

// ── J1. append two lines, read them back in ts order ──

#[test]
fn j1_append_then_read_round_trips_in_ts_order() {
    let fx = Fx::new();
    assert!(!fx.app().exists());
    journal::append(&fx.app(), Some("U1"), "U2", Some("O2"), 1_700_000_500_000);
    journal::append(&fx.app(), None, "U1", None, 1_700_000_100_250);
    assert!(fx.journal_file().is_file(), "journal not written at {}", fx.journal_file().display());

    // On disk: one JSON object per line, in append order, ms timestamps.
    let text = fs::read_to_string(fx.journal_file()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0]["ts"], 1_700_000_500_000_i64);
    assert_eq!(lines[0]["fromUuid"], "U1");
    assert_eq!(lines[0]["toUuid"], "U2");
    assert_eq!(lines[0]["toOrg"], "O2");
    assert_eq!(lines[1]["ts"], 1_700_000_100_250_i64);
    assert!(lines[1].get("fromUuid").is_some_and(Value::is_null), "{}", lines[1]);
    assert!(lines[1].get("toOrg").is_some_and(Value::is_null), "{}", lines[1]);
    assert_eq!(lines[1]["toUuid"], "U1");

    // Read: sorted by ts, ms -> seconds.
    let switches = journal::read(&fx.app());
    assert_eq!(switches.len(), 2, "{switches:?}");
    let first = &switches[0];
    assert!(close(first.ts, 1_700_000_100.25), "ts {}", first.ts);
    assert_eq!(first.from_uuid, None);
    assert_eq!(first.to_uuid, "U1");
    assert_eq!(first.to_org, None);
    let second = &switches[1];
    assert!(close(second.ts, 1_700_000_500.0), "ts {}", second.ts);
    assert_eq!(second.from_uuid.as_deref(), Some("U1"));
    assert_eq!(second.to_uuid, "U2");
    assert_eq!(second.to_org.as_deref(), Some("O2"));
}

// ── J2. bad lines and non-object lines are skipped ──

#[test]
fn j2_bad_lines_are_skipped() {
    let fx = Fx::new();
    fs::create_dir_all(fx.app()).unwrap();
    let text = concat!(
        r#"{"ts":2000,"fromUuid":"U1","toUuid":"U2","toOrg":null}"#,
        "\n",
        "not json at all\n",
        "[1, 2, 3]\n",
        "\"a string\"\n",
        "\n",
        r#"{"ts":1000,"fromUuid":null,"toUuid":"U1","toOrg":"O1"}"#,
        "\n",
    );
    fs::write(fx.journal_file(), text).unwrap();

    let switches = journal::read(&fx.app());
    assert_eq!(switches.len(), 2, "{switches:?}");
    assert!(close(switches[0].ts, 1.0), "ts {}", switches[0].ts);
    assert_eq!(switches[0].to_uuid, "U1");
    assert_eq!(switches[0].to_org.as_deref(), Some("O1"));
    assert!(close(switches[1].ts, 2.0), "ts {}", switches[1].ts);
    assert_eq!(switches[1].from_uuid.as_deref(), Some("U1"));
    assert_eq!(switches[1].to_uuid, "U2");
}

// ── J3. no journal file ──

#[test]
fn j3_missing_file_is_empty() {
    let fx = Fx::new();
    assert!(journal::read(&fx.app()).is_empty());
    fs::create_dir_all(fx.app()).unwrap();
    assert!(journal::read(&fx.app()).is_empty());
}

// ── J4. the account live at a time ──

#[test]
fn j4_account_at() {
    let switches = vec![switch(500.0, Some("A"), "B"), switch(900.0, Some("B"), "C")];
    assert_eq!(journal::account_at(&switches, 100.0).as_deref(), Some("A"), "before the first switch");
    assert_eq!(journal::account_at(&switches, 500.0).as_deref(), Some("B"), "at a switch");
    assert_eq!(journal::account_at(&switches, 700.0).as_deref(), Some("B"));
    assert_eq!(journal::account_at(&switches, 1000.0).as_deref(), Some("C"));
    assert_eq!(journal::account_at(&[], 700.0), None);
}

// ── J5. a request less than 60 s after a switch ──

#[test]
fn j5_just_after_switch() {
    let switches = vec![switch(500.0, Some("A"), "B"), switch(900.0, Some("B"), "C")];
    assert!(journal::just_after_switch(&switches, 500.0), "0 s after");
    assert!(journal::just_after_switch(&switches, 530.0), "30 s after");
    assert!(!journal::just_after_switch(&switches, 560.0), "exactly 60 s after");
    assert!(!journal::just_after_switch(&switches, 590.0), "90 s after");
    assert!(!journal::just_after_switch(&switches, 499.0), "before the switch");
    assert!(journal::just_after_switch(&switches, 910.0), "10 s after the second switch");
    assert!(!journal::just_after_switch(&[], 500.0));
}

// ── J6. number and model formatting ──

#[test]
fn j6_human_and_short_model() {
    assert_eq!(human(1_234_567), "1.2M");
    assert_eq!(human(45_200), "45.2k");
    assert_eq!(human(812), "812");
    assert_eq!(short_model("claude-opus-5-5"), "opus 5.5");
    assert_eq!(short_model("claude-haiku-5-5"), "haiku 5.5");
    assert_eq!(short_model("claude-sonnet-4-5-20250929"), "sonnet 4.5");
}
