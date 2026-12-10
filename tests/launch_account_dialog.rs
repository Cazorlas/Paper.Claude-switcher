//! `launch` switches the account on purpose, so Claude Code's "This session
//! belongs to another account" dialog is turned off for the spawned process.
//! Pure functions only: nothing here spawns `claude` or touches the home.

use claude_switch::account_dialog::{account_switch_args, dialog_env, parse_claude_version};
use std::ffi::OsStr;

const DISABLE: (&str, &str) = ("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "1");
const FLAG: &str = "--allow-account-switch";

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|arg| arg.to_string()).collect()
}

fn assert_flag_appended(input: &[&str], version: (u32, u32, u32)) {
    let mut expected = args(input);
    expected.push(FLAG.to_string());
    assert_eq!(account_switch_args(&args(input), Some(version)), expected);
}

fn assert_unchanged(input: &[&str], version: Option<(u32, u32, u32)>) {
    assert_eq!(account_switch_args(&args(input), version), args(input));
}

#[test]
fn unset_env_disables_the_dialog() {
    assert_eq!(dialog_env(None), Some(DISABLE));
}

#[test]
fn users_zero_wins() {
    assert_eq!(dialog_env(Some(OsStr::new("0"))), None);
}

#[test]
fn users_one_wins() {
    assert_eq!(dialog_env(Some(OsStr::new("1"))), None);
}

#[test]
fn empty_env_counts_as_unset() {
    assert_eq!(dialog_env(Some(OsStr::new(""))), Some(DISABLE));
}

#[test]
fn parses_the_version_line() {
    assert_eq!(
        parse_claude_version("2.1.341 (Claude Code)\n"),
        Some((2, 1, 341))
    );
}

#[test]
fn rejects_a_garbage_version() {
    assert_eq!(parse_claude_version("garbage"), None);
}

#[test]
fn print_continue_gets_the_flag() {
    assert_flag_appended(&["-p", "--continue", "hi"], (2, 1, 341));
}

#[test]
fn long_print_short_resume_gets_the_flag() {
    assert_flag_appended(&["--print", "-r", "abc"], (2, 2, 0));
}

#[test]
fn resume_with_equals_gets_the_flag() {
    assert_flag_appended(&["-p", "--resume=abc"], (3, 0, 0));
}

#[test]
fn older_cli_is_left_alone() {
    assert_unchanged(&["-p", "-c"], Some((2, 1, 340)));
}

#[test]
fn print_without_continuing_is_left_alone() {
    assert_unchanged(&["-p", "hi"], Some((2, 1, 341)));
}

#[test]
fn interactive_resume_is_left_alone() {
    assert_unchanged(&["--resume"], Some((2, 1, 341)));
}

#[test]
fn flag_is_not_duplicated() {
    assert_unchanged(&["-p", "-c", FLAG], Some((2, 1, 341)));
}

#[test]
fn unknown_version_is_left_alone() {
    assert_unchanged(&["-p", "-c"], None);
}
