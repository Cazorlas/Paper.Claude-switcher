//! The `tokens` report: totals per account and one row per prompt, built from
//! the ledger's prompts and requests. Holds only numbers, aliases, model ids
//! and project basenames.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, SecondsFormat};
use serde_json::{Map, Value, json};

use super::{PromptRow, RequestRow};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Total {
    pub sent: u64,
    pub received: u64,
    pub calls: u64,
    pub prompts: u64,
    pub cache_read: u64,
    pub uncertain_calls: u64,
    pub uncertain_sent: u64,
}

/// One account's part of a prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Share {
    pub calls: u64,
    pub sent: u64,
    pub received: u64,
}

#[derive(Debug, Clone)]
pub struct PromptReport {
    pub ts: f64,
    /// The account of the prompt's first request.
    pub account: String,
    /// Every account the prompt's requests went to, in first-use order.
    pub accounts: Vec<(String, Share)>,
    pub project: String,
    pub calls: u64,
    pub sent: u64,
    pub received: u64,
    pub cache_read: u64,
    pub peak_context: u64,
    pub models: BTreeMap<String, u64>,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub hours: f64,
    /// Sorted by alias.
    pub totals: BTreeMap<String, Total>,
    /// The last `limit` prompts of the window, oldest first.
    pub prompts: Vec<PromptReport>,
}

/// Builds the report from requests replied at or after `since`. `credit`
/// names the account of a request from its send time; `uncertain` says when
/// that guess may be wrong.
pub fn build(
    hours: f64,
    prompts: &[PromptRow],
    requests: &[RequestRow],
    since: f64,
    limit: usize,
    credit: impl Fn(f64) -> String,
    uncertain: impl Fn(f64) -> bool,
) -> Report {
    let mut by_prompt: HashMap<&str, Vec<&RequestRow>> = HashMap::new();
    for request in requests.iter().filter(|r| r.ts >= since) {
        by_prompt.entry(&request.prompt).or_default().push(request);
    }
    let mut totals: BTreeMap<String, Total> = BTreeMap::new();
    let mut rows = Vec::new();
    for prompt in prompts {
        let Some(mut list) = by_prompt.remove(prompt.key.as_str()) else {
            continue;
        };
        list.sort_by(|a, b| a.sent_ts.total_cmp(&b.sent_ts).then(a.ts.total_cmp(&b.ts)));
        rows.push(prompt_report(prompt.ts, &prompt.project, &list, &credit, &uncertain, &mut totals));
    }
    // Requests whose prompt the ledger does not list (should not happen).
    let mut orphans: Vec<(&str, Vec<&RequestRow>)> = by_prompt.into_iter().collect();
    orphans.sort_by(|a, b| a.0.cmp(b.0));
    for (_, mut list) in orphans {
        list.sort_by(|a, b| a.sent_ts.total_cmp(&b.sent_ts).then(a.ts.total_cmp(&b.ts)));
        let ts = list[0].sent_ts;
        rows.push(prompt_report(ts, "", &list, &credit, &uncertain, &mut totals));
    }
    rows.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    let skip = rows.len().saturating_sub(limit);
    let prompts = rows.into_iter().skip(skip).collect();
    Report { hours, totals, prompts }
}

fn prompt_report(
    ts: f64,
    project: &str,
    requests: &[&RequestRow],
    credit: &impl Fn(f64) -> String,
    uncertain: &impl Fn(f64) -> bool,
    totals: &mut BTreeMap<String, Total>,
) -> PromptReport {
    let mut row = PromptReport {
        ts,
        account: String::new(),
        accounts: Vec::new(),
        project: project.to_owned(),
        calls: 0,
        sent: 0,
        received: 0,
        cache_read: 0,
        peak_context: 0,
        models: BTreeMap::new(),
    };
    for request in requests {
        let alias = credit(request.sent_ts);
        let index = match row.accounts.iter().position(|(a, _)| *a == alias) {
            Some(index) => index,
            None => {
                row.accounts.push((alias.clone(), Share::default()));
                totals.entry(alias.clone()).or_default().prompts += 1;
                row.accounts.len() - 1
            }
        };
        let share = &mut row.accounts[index].1;
        share.calls += 1;
        share.sent = share.sent.saturating_add(request.sent);
        share.received = share.received.saturating_add(request.received);

        let total = totals.entry(alias).or_default();
        total.calls += 1;
        total.sent = total.sent.saturating_add(request.sent);
        total.received = total.received.saturating_add(request.received);
        total.cache_read = total.cache_read.saturating_add(request.cache_read);
        if uncertain(request.sent_ts) {
            total.uncertain_calls += 1;
            total.uncertain_sent = total.uncertain_sent.saturating_add(request.sent);
        }

        row.calls += 1;
        row.sent = row.sent.saturating_add(request.sent);
        row.received = row.received.saturating_add(request.received);
        row.cache_read = row.cache_read.saturating_add(request.cache_read);
        row.peak_context = row.peak_context.max(request.sent);
        *row.models.entry(request.model.clone()).or_insert(0) += 1;
    }
    row.account = row.accounts.first().map(|(a, _)| a.clone()).unwrap_or_else(|| "?".to_owned());
    row
}

impl Report {
    /// The `--json` shape, keys in a fixed order.
    pub fn to_json(&self) -> Value {
        let mut totals = Map::new();
        for (alias, t) in &self.totals {
            totals.insert(alias.clone(), json!({
                "sent": t.sent,
                "received": t.received,
                "calls": t.calls,
                "prompts": t.prompts,
                "cacheRead": t.cache_read,
                "uncertainCalls": t.uncertain_calls,
                "uncertainSent": t.uncertain_sent,
            }));
        }
        let prompts: Vec<Value> = self.prompts.iter().map(|p| {
            let mut accounts = Map::new();
            for (alias, share) in &p.accounts {
                accounts.insert(alias.clone(), json!({
                    "calls": share.calls, "sent": share.sent, "received": share.received,
                }));
            }
            json!({
                "ts": iso_seconds(p.ts),
                "account": p.account,
                "accounts": accounts,
                "project": p.project,
                "calls": p.calls,
                "sent": p.sent,
                "received": p.received,
                "cacheRead": p.cache_read,
                "peakContext": p.peak_context,
                "models": p.models,
            })
        }).collect();
        json!({
            "schemaVersion": 1,
            "hours": self.hours,
            "accountsEstimated": true,
            "totals": totals,
            "prompts": prompts,
        })
    }
}

/// RFC 3339 UTC, whole seconds, `Z`.
pub fn iso_seconds(ts: f64) -> String {
    DateTime::from_timestamp(ts.floor() as i64, 0)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// `812`, `45.2k`, `1.2M`.
pub fn human(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// `claude-opus-5-5` -> `opus 5.5`; `claude-sonnet-4-5-20250929` -> `sonnet 4.5`.
pub fn short_model(id: &str) -> String {
    let rest = id.strip_prefix("claude-").unwrap_or(id);
    let mut names = Vec::new();
    let mut version = Vec::new();
    for part in rest.split('-') {
        if part.chars().all(|c| c.is_ascii_digit()) && !part.is_empty() {
            if part.len() < 8 {
                version.push(part);
            }
        } else {
            names.push(part);
        }
    }
    if names.is_empty() {
        return id.to_owned();
    }
    if version.is_empty() {
        names.join("-")
    } else {
        format!("{} {}", names.join("-"), version.join("."))
    }
}
