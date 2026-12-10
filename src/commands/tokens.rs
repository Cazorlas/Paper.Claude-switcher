//! `tokens`: tokens sent and received per prompt, from this computer's Claude
//! Code logs, credited to saved profiles through the switch journal. Reads
//! local files only: no usage fetch, no network. Prompt and reply text is
//! never read into the report, printed or stored.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use chrono::{DateTime, Local};

use crate::output::print_json;
use crate::tokens::journal::{self, Switch};
use crate::tokens::report::{self, Report, human, short_model};
use crate::tokens::Ledger;
use crate::{auth, claude_store, claude_usage, color};

const FOOTER: &str = "Only this computer's Claude Code logs are visible; \
    per-account figures are an estimate from the switch journal.";

/// A saved profile's ids.
struct Saved {
    alias: String,
    uuid: String,
    org: Option<String>,
}

pub(crate) fn tokens_cmd(hours: f64, limit: usize, json: bool) -> Result<()> {
    let hours = if hours.is_nan() { 24.0 } else { hours.clamp(0.1, 192.0) };
    let paths = claude_usage::paths()?;
    let app_home = auth::app_home()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);

    let mut ledger = Ledger::open(&app_home, &paths.config_home);
    ledger.refresh(now);
    let switches = journal::read(&app_home);
    let saved = saved_profiles();
    let live_alias = if switches.is_empty() {
        let live = claude_store::read_live(&paths).ok().flatten();
        live.and_then(|l| alias_for(&saved, l.owner_uuid(), l.owner_organization_uuid()))
    } else {
        None
    };
    let credit = |sent_ts: f64| -> String {
        if switches.is_empty() {
            return live_alias.clone().unwrap_or_else(|| "?".to_owned());
        }
        journal::account_at(&switches, sent_ts)
            .and_then(|uuid| alias_for(&saved, &uuid, switch_org(&switches, sent_ts, &uuid)))
            .unwrap_or_else(|| "?".to_owned())
    };
    let uncertain = |sent_ts: f64| journal::just_after_switch(&switches, sent_ts);
    let since = now - hours * 3600.0;
    let report = report::build(hours, &ledger.prompts(), &ledger.requests(), since, limit, credit, uncertain);

    if json {
        print_json(&report.to_json());
    } else {
        print_text(&report, limit);
    }
    Ok(())
}

/// Saved profiles that name an account; unreadable ones are skipped.
fn saved_profiles() -> Vec<Saved> {
    let Ok(dir) = auth::profiles_dir() else { return Vec::new() };
    let Ok(aliases) = crate::profile::list_profiles() else { return Vec::new() };
    let mut saved: Vec<Saved> = aliases
        .into_iter()
        .filter_map(|alias| {
            let bytes = std::fs::read(dir.join(&alias).join("account.json")).ok()?;
            let account: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let uuid = account.get("accountUuid")?.as_str()?.to_owned();
            let org = account.get("organizationUuid").and_then(|v| v.as_str()).map(str::to_owned);
            Some(Saved { alias, uuid, org })
        })
        .collect();
    saved.sort_by(|a, b| a.alias.cmp(&b.alias));
    saved
}

/// The alias saved for `uuid`, preferring the one in `org` when several are.
fn alias_for(saved: &[Saved], uuid: &str, org: Option<&str>) -> Option<String> {
    let mut matching = saved.iter().filter(|s| s.uuid == uuid).peekable();
    let first = matching.peek().map(|s| s.alias.clone())?;
    Some(
        matching
            .find(|s| org.is_some() && s.org.as_deref() == org)
            .map(|s| s.alias.clone())
            .unwrap_or(first),
    )
}

/// The organization the switch to `uuid` in force at `ts` named.
fn switch_org<'a>(switches: &'a [Switch], ts: f64, uuid: &str) -> Option<&'a str> {
    switches
        .iter()
        .rev()
        .find(|s| s.ts <= ts)
        .filter(|s| s.to_uuid == uuid)
        .and_then(|s| s.to_org.as_deref())
}

fn cut(text: &str, width: usize) -> String {
    text.chars().take(width).collect()
}

fn print_text(report: &Report, limit: usize) {
    println!(
        "Tokens from this computer's Claude Code logs, last {}h (sent = input + cache read + cache write; received = output)",
        report.hours
    );
    println!();
    if report.totals.is_empty() {
        println!("{}", color::dim("No requests in this window."));
    } else {
        let width = report.totals.keys().map(|a| a.chars().count()).max().unwrap_or(0).max(7);
        println!(
            "{}",
            color::bold(&format!(
                "{:<width$}  {:>8}  {:>8}  {:>6}  {:>7}  {:>10}",
                "Account", "Sent", "Received", "Calls", "Prompts", "Cache read"
            ))
        );
        for (alias, t) in &report.totals {
            println!(
                "{:<width$}  {:>8}  {:>8}  {:>6}  {:>7}  {:>10}",
                alias,
                human(t.sent),
                human(t.received),
                t.calls,
                t.prompts,
                human(t.cache_read)
            );
        }
    }

    let mut split = false;
    if limit > 0 && !report.prompts.is_empty() {
        let accts: Vec<String> = report
            .prompts
            .iter()
            .map(|p| p.accounts.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>().join(">"))
            .collect();
        split = report.prompts.iter().any(|p| p.accounts.len() > 1);
        let acct_width = accts.iter().map(|a| a.chars().count()).max().unwrap_or(0).max(4);
        println!();
        println!(
            "{}",
            color::bold(&format!(
                "{:<11}  {:<acct_width$}  {:<16}  {:>5}  {:>8}  {:>8}  {:>8}  {}",
                "Time", "Acct", "Project", "Calls", "Sent", "Received", "Peak", "Models"
            ))
        );
        for (p, acct) in report.prompts.iter().zip(&accts) {
            let time = DateTime::from_timestamp(p.ts.floor() as i64, 0)
                .map(|t| t.with_timezone(&Local).format("%m-%d %H:%M").to_string())
                .unwrap_or_default();
            let models: Vec<String> = p.models.keys().map(|m| cut(&short_model(m), 10)).collect();
            println!(
                "{:<11}  {:<acct_width$}  {:<16}  {:>5}  {:>8}  {:>8}  {:>8}  {}",
                time,
                acct,
                cut(&p.project, 16),
                p.calls,
                human(p.sent),
                human(p.received),
                human(p.peak_context),
                models.join(", ")
            );
        }
    }

    let (calls, sent) = report
        .totals
        .values()
        .fold((0, 0), |(c, s), t| (c + t.uncertain_calls, s + t.uncertain_sent));
    if calls > 0 || split {
        println!();
    }
    if calls > 0 {
        let noun = if calls == 1 { "call" } else { "calls" };
        println!(
            "{}",
            color::dim(&format!(
                "{calls} {noun} ({} sent) came less than 60 s after a switch and may belong to the account before it.",
                human(sent)
            ))
        );
    }
    if split {
        println!("{}", color::dim("a>b: the prompt's calls went to account a, then to account b."));
    }
    println!();
    println!("{FOOTER}");
}
