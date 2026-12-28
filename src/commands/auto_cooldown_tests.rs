//! Tests for the `auto` cooldown rule (rows A1-A6). The CLI rows are in
//! `tests/auto_cooldown.rs`.

use super::*;

fn check(last_switch_ts: Option<f64>, cooldown_secs: u64) -> bool {
    in_cooldown(last_switch_ts, 1000.0, Duration::from_secs(cooldown_secs))
}

#[test]
fn a1_no_switch_is_no_cooldown() {
    assert!(!check(None, 300));
}

#[test]
fn a2_a_switch_just_now_is_in_cooldown() {
    assert!(check(Some(990.0), 300));
}

#[test]
fn a3_one_second_before_the_end_is_in_cooldown() {
    assert!(check(Some(701.0), 300));
}

#[test]
fn a4_the_cooldown_ends_at_its_length() {
    assert!(!check(Some(700.0), 300));
}

#[test]
fn a5_a_switch_after_now_is_ignored() {
    assert!(!check(Some(1500.0), 300));
}

#[test]
fn a6_a_zero_cooldown_is_off() {
    assert!(!check(Some(1000.0), 0));
}
