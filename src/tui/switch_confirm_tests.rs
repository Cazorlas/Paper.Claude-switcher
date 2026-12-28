//! The TUI asks before a costly switch (rows C1-C9) and the text of that
//! question (rows D1-D4).
//!
//! A started switch runs on another thread and reads the home folders from the
//! environment, so every test waits for it (`press_use`, `settle`) before it
//! asserts: a failed assertion would restore the real homes under it.

use super::tests::EnvHome;
use super::*;
use crate::tokens::journal;
use crate::tokens::open_sessions::OpenSessions;
use crate::tui::ui::switch_prompt;

const THREE_OPEN: OpenSessions = OpenSessions { count: 3, context_tokens: 500_000 };

/// Accounts "a" and "b" with `current` live and "b" selected.
fn app(current: &str, open: Option<OpenSessions>) -> App {
    let path = profile_auth_path("b").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{}").unwrap();

    let mut app = App::new();
    for alias in ["a", "b"] {
        app.accounts.push(AccountEntry {
            alias: alias.into(),
            info: AccountInfo::default(),
            usage: UsageStatus::Idle,
            is_current: alias == current,
        });
    }
    app.view_indices = vec![0, 1];
    app.selected = 1;
    app.open_sessions = open;
    app
}

/// Journals a switch made `secs` ago.
fn switched_ago(secs: i64) {
    let ts_ms = chrono::Utc::now().timestamp_millis() - secs * 1000;
    journal::append(&auth::app_home().unwrap(), Some("U2"), "U1", None, ts_ms);
}

/// The status and the switch in flight right after an action.
struct Seen {
    status: String,
    in_flight: Option<String>,
}

async fn settle(app: &mut App) -> Seen {
    let seen = Seen {
        status: app.status_msg.clone().unwrap_or_default(),
        in_flight: app.switching_alias.clone(),
    };
    app.wait_for_switch_completion().await;
    seen
}

async fn press_use(app: &mut App) -> Seen {
    app.handle_accounts_key(KeyCode::Char('u'));
    settle(app).await
}

fn assert_started(app: &App, seen: &Seen) {
    assert!(app.confirm.is_none(), "no question expected");
    assert_eq!(seen.in_flight.as_deref(), Some("b"));
    assert_eq!(seen.status, "Switching to b...");
}

fn assert_asked(app: &App, seen: &Seen, mins: Option<u64>, sessions: OpenSessions) {
    assert_eq!(seen.in_flight, None, "the switch started without asking");
    match &app.confirm {
        Some(ConfirmAction::Switch { alias, last_switch_mins, open }) => {
            assert_eq!((alias.as_str(), *last_switch_mins, *open), ("b", mins, sessions));
        }
        _ => panic!("expected the switch question"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn c1_nothing_known_starts() {
    let _home = EnvHome::new();
    let mut app = app("a", None);
    let seen = press_use(&mut app).await;
    assert_started(&app, &seen);
}

#[tokio::test(flavor = "current_thread")]
async fn c2_no_open_session_starts() {
    let _home = EnvHome::new();
    let mut app = app("a", Some(OpenSessions::default()));
    let seen = press_use(&mut app).await;
    assert_started(&app, &seen);
}

#[tokio::test(flavor = "current_thread")]
async fn c3_open_sessions_ask() {
    let _home = EnvHome::new();
    let mut app = app("a", Some(THREE_OPEN));
    let seen = press_use(&mut app).await;
    assert_asked(&app, &seen, None, THREE_OPEN);
}

#[tokio::test(flavor = "current_thread")]
async fn c4_a_switch_2_min_ago_asks() {
    let _home = EnvHome::new();
    switched_ago(125);
    let mut app = app("a", None);
    let seen = press_use(&mut app).await;
    assert_asked(&app, &seen, Some(2), OpenSessions::default());
}

#[tokio::test(flavor = "current_thread")]
async fn c5_a_switch_16_min_ago_starts() {
    let _home = EnvHome::new();
    switched_ago(16 * 60);
    let mut app = app("a", None);
    let seen = press_use(&mut app).await;
    assert_started(&app, &seen);
}

#[tokio::test(flavor = "current_thread")]
async fn c6_the_current_account_starts() {
    let _home = EnvHome::new();
    let mut app = app("b", Some(THREE_OPEN));
    let seen = press_use(&mut app).await;
    assert_started(&app, &seen);
}

#[tokio::test(flavor = "current_thread")]
async fn c7_confirming_starts_the_switch_and_keeps_the_tui() {
    let _home = EnvHome::new();
    let mut app = app("a", Some(THREE_OPEN));
    let seen = press_use(&mut app).await;
    assert_asked(&app, &seen, None, THREE_OPEN);

    let quit = app.confirm_action();
    let seen = settle(&mut app).await;

    assert!(!quit, "confirming a switch must not quit the TUI");
    assert_started(&app, &seen);
}

#[tokio::test(flavor = "current_thread")]
async fn c8_cancelling_starts_nothing() {
    let _home = EnvHome::new();
    let mut app = app("a", Some(THREE_OPEN));
    let seen = press_use(&mut app).await;
    assert_asked(&app, &seen, None, THREE_OPEN);

    app.cancel_confirm();
    let seen = settle(&mut app).await;

    assert!(app.confirm.is_none());
    assert_eq!(seen.in_flight, None);
}

#[tokio::test(flavor = "current_thread")]
async fn c9_a_switch_in_flight_is_reported_without_asking() {
    let _home = EnvHome::new();
    let mut app = app("a", Some(THREE_OPEN));
    // No task behind it, so there is nothing to wait for.
    app.switching_alias = Some("c".into());

    app.handle_accounts_key(KeyCode::Char('u'));

    assert!(app.confirm.is_none(), "no question while a switch is in flight");
    assert_eq!(app.switching_alias.as_deref(), Some("c"));
    let status = app.status_msg.clone().unwrap_or_default();
    assert!(status.contains("Account switch already in progress"), "{status}");
}

#[test]
fn d1_prompt_with_last_switch_and_sessions() {
    assert_eq!(
        switch_prompt("b", Some(2), THREE_OPEN),
        "Switch to 'b'? last 2m ago · 3 recent sessions resend ~500.0k (y/n)"
    );
}

#[test]
fn d2_prompt_with_one_session() {
    assert_eq!(
        switch_prompt("b", None, OpenSessions { count: 1, context_tokens: 90_000 }),
        "Switch to 'b'? 1 recent session resends ~90.0k (y/n)"
    );
}

#[test]
fn d3_prompt_with_a_switch_just_now() {
    assert_eq!(
        switch_prompt("b", Some(0), OpenSessions::default()),
        "Switch to 'b'? last <1m ago (y/n)"
    );
}

#[test]
fn d4_a_long_prompt_fits_80_columns() {
    let open = OpenSessions { count: 39, context_tokens: 7_000_000 };
    let prompt = switch_prompt("tvthung1998", Some(14), open);
    assert!(prompt.chars().count() <= 80, "{prompt:?}");
    assert!(prompt.ends_with("(y/n)"), "{prompt:?}");
}
