//! Tests for `auto` with a blind active account (its usage refresh got a 429
//! and its reading is frozen). Port of claude-swap issue #208
//! (71fb686 / 0ff32d6 / ba9387d / 447e759).

use super::*;
use std::collections::{HashMap, HashSet};

const NOW: i64 = 1_800_000_000;
const TICK: i64 = NOW - 5;

fn opts() -> AutoOptions {
    AutoOptions {
        threshold: 90.0,
        margin: 10.0,
        interval: Duration::from_secs(60),
        cooldown: Duration::from_secs(300),
        once: true,
        dry_run: false,
        json: false,
    }
}

fn cand(alias: &str, used_5h: f64, used_7d: f64) -> usage::Candidate {
    usage::Candidate {
        alias: alias.into(),
        used_5h,
        resets_at_5h: None,
        used_7d,
        resets_at_7d: None,
        has_5h_data: true,
        has_7d_data: true,
        is_team: false,
        is_free: false,
        last_used: 0,
        now: 0,
        pool_size: 2,
        pool_exhausted: 0,
        team_priority: false,
    }
}

fn rs(paused: bool, fetched_at: Option<i64>) -> ReadState {
    ReadState { paused, fetched_at }
}

fn peers(list: &[(&str, ReadState)]) -> HashMap<String, ReadState> {
    list.iter().map(|(a, s)| (a.to_string(), *s)).collect()
}

/// Run `decide_blind` with active "a" (or `current`) in state `active`.
fn run(
    current: &str,
    ranked: &[(usage::Candidate, f64)],
    limited_now: bool,
    active: ReadState,
    peer_states: &HashMap<String, ReadState>,
    untrusted: &HashSet<String>,
) -> Decision {
    let blind = Blind {
        active,
        peers: peer_states,
        untrusted,
        now: NOW,
        tick_start: TICK,
    };
    decide_blind(current, ranked, limited_now, &opts(), 20.0, &blind)
}

fn verified_now() -> ReadState {
    rs(false, Some(NOW))
}

// --- 1-3: helpers ---------------------------------------------------------

#[test]
fn stale_ok_secs_is_five_minutes() {
    assert_eq!(STALE_OK_SECS, 300);
}

#[test]
fn active_blind_rules() {
    assert!(active_blind(rs(true, Some(NOW - 301)), NOW));
    assert!(!active_blind(rs(true, Some(NOW - 300)), NOW));
    assert!(active_blind(rs(true, None), NOW));
    assert!(!active_blind(rs(false, Some(NOW - 9999)), NOW));
}

#[test]
fn verified_rules() {
    assert!(verified(rs(false, Some(TICK)), TICK));
    assert!(!verified(rs(false, Some(TICK - 1)), TICK));
    assert!(!verified(rs(true, Some(NOW)), TICK));
    assert!(!verified(rs(false, None), TICK));
}

#[test]
fn still_untrusted_rules() {
    assert!(still_untrusted(rs(true, Some(NOW)), NOW - 60));
    assert!(still_untrusted(rs(false, Some(NOW - 60)), NOW - 60));
    assert!(!still_untrusted(rs(false, Some(NOW)), NOW - 60));
    assert!(still_untrusted(rs(false, None), NOW - 60));
}

// --- 4-11: decide_blind with a paused active ------------------------------

#[test]
fn blind_active_waits_before_the_grace_runs_out() {
    let r = vec![(cand("b", 10.0, 10.0), 2.0), (cand("a", 50.0, 10.0), 1.0)];
    let p = peers(&[("b", verified_now())]);
    match run("a", &r, false, rs(true, Some(NOW - 400)), &p, &HashSet::new()) {
        Decision::StaleWait { detail } => assert!(
            detail.contains("5h 50% read 6m ago, usage refresh rate-limited"),
            "{detail}"
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn blind_active_moves_to_a_verified_peer_after_the_grace() {
    let r = vec![(cand("b", 10.0, 10.0), 2.0), (cand("a", 50.0, 10.0), 1.0)];
    let p = peers(&[("b", verified_now())]);
    match run("a", &r, false, rs(true, Some(NOW - 500)), &p, &HashSet::new()) {
        Decision::Switch { alias, trigger, .. } => {
            assert_eq!(alias, "b");
            assert_eq!(trigger, Trigger::ActiveStale);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn blind_active_target_must_be_verified_and_have_room() {
    let active = rs(true, Some(NOW - 500));
    // (peer pressure, peer state, expect switch)
    let cases: Vec<(f64, ReadState, bool)> = vec![
        (74.0, verified_now(), true),
        (98.0, verified_now(), false),
        (85.0, verified_now(), false),
        (10.0, rs(false, Some(TICK - 200)), false),
        (10.0, rs(true, Some(NOW)), false),
    ];
    for (pb, sb, expect_switch) in cases {
        let r = vec![(cand("a", 70.0, 10.0), 1.0), (cand("b", pb, 10.0), 2.0)];
        let p = peers(&[("b", sb)]);
        let d = run("a", &r, false, active, &p, &HashSet::new());
        if expect_switch {
            match d {
                Decision::Switch { alias, trigger, .. } => {
                    assert_eq!(alias, "b");
                    assert_eq!(trigger, Trigger::ActiveStale);
                }
                other => panic!("b {pb}% {sb:?}: {other:?}"),
            }
        } else {
            assert!(
                matches!(d, Decision::NoVerifiedTarget { .. }),
                "b {pb}% {sb:?}: {d:?}"
            );
        }
    }
}

#[test]
fn blind_active_takes_the_first_verified_peer_in_ranked_order() {
    let r = vec![
        (cand("c", 20.0, 10.0), 3.0),
        (cand("b", 10.0, 10.0), 2.0),
        (cand("a", 58.0, 10.0), 1.0),
    ];
    let p = peers(&[("b", verified_now()), ("c", verified_now())]);
    match run("a", &r, false, rs(true, Some(NOW - 500)), &p, &HashSet::new()) {
        Decision::Switch { alias, trigger, .. } => {
            assert_eq!(alias, "c");
            assert_eq!(trigger, Trigger::ActiveStale);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_account_paused_gives_no_verified_target() {
    let r = vec![(cand("b", 10.0, 10.0), 2.0), (cand("a", 50.0, 10.0), 1.0)];
    let p = peers(&[("b", rs(true, Some(NOW)))]);
    match run("a", &r, false, rs(true, Some(NOW - 500)), &p, &HashSet::new()) {
        Decision::NoVerifiedTarget { detail } => assert!(
            detail.ends_with("; staying: no other account has a recent reading with room to spare"),
            "{detail}"
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn frozen_reading_at_the_line_is_acted_on_at_once() {
    let r = vec![(cand("b", 10.0, 10.0), 2.0), (cand("a", 95.0, 10.0), 1.0)];
    let p = peers(&[("b", verified_now())]);
    match run("a", &r, false, rs(true, Some(NOW - 10)), &p, &HashSet::new()) {
        Decision::Switch { alias, trigger, .. } => {
            assert_eq!(alias, "b");
            assert_eq!(trigger, Trigger::Proactive);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn limited_now_on_a_frozen_reading_is_acted_on_at_once() {
    let r = vec![(cand("b", 10.0, 10.0), 2.0), (cand("a", 20.0, 10.0), 1.0)];
    let p = peers(&[("b", verified_now())]);
    match run("a", &r, true, rs(true, Some(NOW - 10)), &p, &HashSet::new()) {
        Decision::Switch { alias, trigger, .. } => {
            assert_eq!(alias, "b");
            assert_eq!(trigger, Trigger::AtLimit);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn fresh_active_under_the_line_stays() {
    let r = vec![(cand("b", 10.0, 10.0), 2.0), (cand("a", 50.0, 10.0), 1.0)];
    let p = peers(&[("b", verified_now())]);
    assert!(matches!(
        run("a", &r, false, rs(false, Some(NOW)), &p, &HashSet::new()),
        Decision::Stay { .. }
    ));
}

#[test]
fn single_blind_profile_reports_its_frozen_reading() {
    let r = vec![(cand("a", 70.0, 10.0), 1.0)];
    match run("a", &r, false, rs(true, Some(NOW - 500)), &peers(&[]), &HashSet::new()) {
        Decision::NoVerifiedTarget { detail } => assert!(
            detail.starts_with("5h 70% read 8m ago, usage refresh rate-limited"),
            "{detail}"
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn single_blind_profile_with_no_reading() {
    let r: Vec<(usage::Candidate, f64)> = vec![];
    match run("a", &r, false, rs(true, None), &peers(&[]), &HashSet::new()) {
        Decision::NoVerifiedTarget { detail } => assert!(
            detail.starts_with("no current reading, usage refresh rate-limited"),
            "{detail}"
        ),
        other => panic!("{other:?}"),
    }
}

// --- 12-14: untrusted aliases on the normal path --------------------------

fn untrusted_a() -> HashSet<String> {
    ["a".to_string()].into_iter().collect()
}

#[test]
fn normal_path_skips_an_untrusted_alias() {
    let r = vec![(cand("a", 70.0, 10.0), 1.0), (cand("b", 91.0, 10.0), 2.0)];
    let p = peers(&[("a", rs(true, Some(NOW - 600)))]);
    assert!(matches!(
        run("b", &r, false, verified_now(), &p, &untrusted_a()),
        Decision::Blocked { .. }
    ));
}

#[test]
fn at_limit_escape_may_land_on_an_untrusted_alias() {
    let r = vec![(cand("a", 70.0, 10.0), 1.0), (cand("b", 91.0, 10.0), 2.0)];
    let p = peers(&[("a", rs(true, Some(NOW - 600)))]);
    match run("b", &r, true, verified_now(), &p, &untrusted_a()) {
        Decision::Switch { alias, trigger, .. } => {
            assert_eq!(alias, "a");
            assert_eq!(trigger, Trigger::AtLimit);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn alias_read_again_is_trusted_again() {
    let r = vec![(cand("a", 70.0, 10.0), 1.0), (cand("b", 91.0, 10.0), 2.0)];
    let p = peers(&[("a", verified_now())]);
    match run("b", &r, false, verified_now(), &p, &HashSet::new()) {
        Decision::Switch { alias, trigger, .. } => {
            assert_eq!(alias, "a");
            assert_eq!(trigger, Trigger::Proactive);
        }
        other => panic!("{other:?}"),
    }
}

// --- 15: exit codes -------------------------------------------------------

#[test]
fn exit_codes_per_decision() {
    assert_eq!(
        decision_exit_code(&Decision::StaleWait { detail: String::new() }),
        2
    );
    assert_eq!(
        decision_exit_code(&Decision::NoVerifiedTarget { detail: String::new() }),
        2
    );
    assert_eq!(decision_exit_code(&Decision::Blocked { pressure: 95.0 }), 3);
    assert_eq!(decision_exit_code(&Decision::Stay { pressure: 50.0 }), 2);
    assert_eq!(
        decision_exit_code(&Decision::Switch {
            alias: "b".into(),
            from_pressure: 95.0,
            to_pressure: 10.0,
            trigger: Trigger::Proactive,
        }),
        0
    );
}
