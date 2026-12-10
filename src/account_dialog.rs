//! `launch` switches the account on purpose, so Claude Code's "This session
//! belongs to another account" check must not stop the spawned `claude`.
//! Since 2.1.339 `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` turns the dialog off;
//! from 2.1.341 `claude -p` that continues a session also needs
//! `--allow-account-switch`. Pure functions; `launch` does the I/O.

use std::ffi::OsStr;

pub const DIALOG_ENV: &str = "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG";
pub const ALLOW_SWITCH_FLAG: &str = "--allow-account-switch";
/// First Claude Code version that knows `--allow-account-switch`.
const ALLOW_SWITCH_SINCE: (u32, u32, u32) = (2, 1, 341);

/// The env var to set on the child, or `None` when the user already set one
/// (their own value wins). An empty value counts as unset.
pub fn dialog_env(existing: Option<&OsStr>) -> Option<(&'static str, &'static str)> {
    match existing {
        Some(value) if !value.is_empty() => None,
        _ => Some((DIALOG_ENV, "1")),
    }
}

/// `2.1.341 (Claude Code)` -> `(2, 1, 341)`.
pub fn parse_claude_version(stdout: &str) -> Option<(u32, u32, u32)> {
    let token = stdout.split_whitespace().next()?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// True when the args run Claude Code non-interactively (`-p` / `--print`).
pub fn is_print_mode(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "-p" || arg == "--print")
}

fn continues_session(args: &[String]) -> bool {
    args.iter().any(|arg| {
        matches!(arg.as_str(), "-c" | "--continue" | "-r" | "--resume")
            || arg.starts_with("--resume=")
            || arg.starts_with("--continue=")
    })
}

/// The args for the child: `--allow-account-switch` is appended only for a
/// print-mode run that continues a session, on a CLI new enough to know it,
/// and only once.
pub fn account_switch_args(args: &[String], version: Option<(u32, u32, u32)>) -> Vec<String> {
    let mut out = args.to_vec();
    let new_enough = version.is_some_and(|v| v >= ALLOW_SWITCH_SINCE);
    if new_enough
        && is_print_mode(args)
        && continues_session(args)
        && !args.iter().any(|arg| arg == ALLOW_SWITCH_FLAG)
    {
        out.push(ALLOW_SWITCH_FLAG.to_string());
    }
    out
}
