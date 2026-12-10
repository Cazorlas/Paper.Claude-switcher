use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::DateTime;
use serde_json::Value;

use crate::claude_api::{
    ClaimError, ClaudeUsage, Endpoints, ResetClaim, SessionReset, UsageError as ApiError,
};
use crate::claude_store::{self, ClaudePaths, LiveAccount};
use crate::usage::{AdditionalRateLimit, UsageError, UsageInfo, WindowUsage};

pub fn paths() -> Result<ClaudePaths> {
    let home = dirs::home_dir().context("could not determine home directory")?;
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    Ok(ClaudePaths::resolve(config_dir.as_deref(), &home))
}

pub fn endpoints() -> Endpoints {
    let defaults = Endpoints::default();
    Endpoints {
        api_base: std::env::var("CS_CLAUDE_API_BASE").unwrap_or(defaults.api_base),
        token_url: std::env::var("CS_CLAUDE_TOKEN_URL").unwrap_or(defaults.token_url),
    }
}

fn window(pct: f64, resets_at: Option<&str>, minutes: i64) -> WindowUsage {
    WindowUsage {
        used_percent: Some(pct),
        resets_at: resets_at
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp()),
        window_minutes: Some(minutes),
    }
}

pub fn usage_info(usage: ClaudeUsage) -> UsageInfo {
    UsageInfo {
        fetched_at: Some(crate::auth::now_unix_secs()),
        primary: usage.five_hour.map(|w| window(w.pct, w.resets_at.as_deref(), 300)),
        secondary: usage.seven_day.map(|w| window(w.pct, w.resets_at.as_deref(), 10080)),
        additional_limits: usage
            .models
            .into_iter()
            .map(|w| AdditionalRateLimit {
                limit_name: Some(w.name),
                secondary: Some(window(w.pct, w.resets_at.as_deref(), 10080)),
                ..Default::default()
            })
            .collect(),
        session_reset: usage.session_reset,
        reset_grants: usage.reset_grants,
        next_reset_grant: usage.next_reset_grant,
        ..Default::default()
    }
}

/// Resets-column cell and whether a reset is left. Usage-limit reset grants
/// (Codex-like reset cards) decide it when the reply carried them: resets left
/// of the grants that have not expired, with the first expiry of those left, e.g. `0` or `1 (10-22)`. Only
/// grants that clear the weekly limit count there; partial ones (e.g. Fable-only) follow as `+1 Fable`. Without
/// grant data the weekly session-reset offer is shown instead.
pub fn resets_label(
    grants: Option<&[crate::claude_api::ResetGrant]>,
    session: Option<&SessionReset>,
) -> (String, bool) {
    let Some(grants) = grants else {
        return match session {
            Some(_) => session_reset_label(session),
            None => ("--".into(), false),
        };
    };
    let now = crate::auth::now_unix_secs();
    let live: Vec<_> = grants
        .iter()
        .filter(|grant| {
            grant
                .ends_at
                .as_deref()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .is_none_or(|at| at.timestamp() > now)
        })
        .collect();
    if live.is_empty() {
        return ("0".into(), false);
    }
    // Full grants clear the weekly limit; partial ones (e.g. Fable-only) do not.
    let (full, partial): (Vec<_>, Vec<_>) = live.into_iter().partition(|grant| grant.clears_weekly());
    let left: u32 = full.iter().map(|grant| grant.resets_left).sum();
    // The first of the remaining full resets to expire, in local time.
    let expires = full
        .iter()
        .filter(|grant| grant.resets_left > 0)
        .filter_map(|grant| grant.ends_at.as_deref())
        .filter_map(|at| DateTime::parse_from_rfc3339(at).ok())
        .min()
        .map(|at| at.with_timezone(&chrono::Local).format("%m-%d").to_string());
    let mut cell = match expires {
        Some(date) => format!("{left} ({date})"),
        None => left.to_string(),
    };
    // Partial resets left, summed per kind in grant order: ` +1 Fable`.
    let mut kinds: Vec<(String, u32)> = Vec::new();
    for grant in partial.iter().filter(|grant| grant.resets_left > 0) {
        let kind = reset_kind(&grant.label);
        match kinds.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, n)) => *n += grant.resets_left,
            None => kinds.push((kind, grant.resets_left)),
        }
    }
    for (kind, n) in &kinds {
        cell.push_str(&format!(" +{n} {kind}"));
    }
    let ready = left > 0
        || partial
            .iter()
            .any(|grant| grant.resets_left > 0 && grant.usable_now);
    (cell, ready)
}

/// The word right before " reset" in a grant label, e.g. `Fable` in
/// "one Fable reset for Max"; `partial` when the label has none.
fn reset_kind(label: &str) -> String {
    label
        .to_ascii_lowercase()
        .find(" reset")
        .and_then(|at| label[..at].split_whitespace().next_back())
        .map(str::to_owned)
        .unwrap_or_else(|| "partial".to_owned())
}

/// Resets-column cell (how many session-limit resets are left) and whether one
/// can be claimed right now. A `next_available_at` still ahead means this
/// week's resets are used: `0 → <when>` in local time. Before the 5-hour wall
/// Claude reports `not_at_wall` with the weekly count. Asked from outside
/// Claude Code it reports `surface` and hides whether the reset was used: `?`.
/// Any other refusal means this account gets none.
pub fn session_reset_label(reset: Option<&SessionReset>) -> (String, bool) {
    let Some(reset) = reset else {
        return ("--".into(), false);
    };
    let next = reset
        .next_available_at
        .as_deref()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .filter(|at| at.timestamp() > crate::auth::now_unix_secs());
    if let Some(next) = next {
        let when = next.with_timezone(&chrono::Local).format("%m-%d %H:%M");
        return (format!("0 \u{2192} {when}"), false);
    }
    if reset.eligible && reset.available {
        return (format!("{} ready", reset.resets_per_week), true);
    }
    match (reset.eligible, reset.ineligible_reason.as_deref()) {
        (true, _) | (false, Some("not_at_wall")) => (reset.resets_per_week.to_string(), false),
        // Asked from outside Claude Code the server does not say whether this
        // week's reset was used, so the count is unknown.
        (false, Some("surface")) => ("?".into(), false),
        _ => ("n/a".into(), false),
    }
}

fn usage_error(error: ApiError) -> UsageError {
    let summary = match &error {
        ApiError::RateLimited { .. } => "rate limited".to_owned(),
        ApiError::Unauthorized => "sign-in expired; log in again".to_owned(),
        ApiError::TokenExpired => "token expired; use Claude Code once to renew it".to_owned(),
        ApiError::Http(status) => format!("HTTP {status}"),
        ApiError::Network(_) => "network error".to_owned(),
        ApiError::BadResponse(_) => "unexpected response".to_owned(),
    };
    UsageError { summary, detail: format!("Claude usage: {error:?}") }
}

/// First renewal instant strictly after `now_unix` of a monthly plan created at
/// `created_rfc3339`, in whole seconds.
pub fn next_renewal(created_rfc3339: &str, now_unix: i64) -> Option<i64> {
    use chrono::{Datelike, NaiveDate, Timelike};

    let created = DateTime::parse_from_rfc3339(created_rfc3339).ok()?.with_timezone(&chrono::Utc);
    let time = created.time().with_nanosecond(0)?;
    let base = i64::from(created.year()) * 12 + i64::from(created.month0());
    // Start close to `now`, one month early, so the loop is a few steps long.
    let now_month = chrono::DateTime::from_timestamp(now_unix, 0)
        .map(|now| i64::from(now.year()) * 12 + i64::from(now.month0()))?;
    let first = (now_month - base - 1).max(1);
    for months in first..first + 3 {
        let index = base + months;
        let year = i32::try_from(index.div_euclid(12)).ok()?;
        let month = u32::try_from(index.rem_euclid(12)).ok()? + 1;
        let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
        let last_day = NaiveDate::from_ymd_opt(next_year, next_month, 1)?.pred_opt()?.day();
        let date = NaiveDate::from_ymd_opt(year, month, created.day().min(last_day))?;
        let instant = date.and_time(time).and_utc().timestamp();
        if instant > now_unix {
            return Some(instant);
        }
    }
    None
}

/// A strict `YYYY-MM-DD` calendar date; anything else (other widths, signs,
/// impossible days) is None.
fn parse_renewal_date(date: &str) -> Option<chrono::NaiveDate> {
    let bytes = date.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() }
        });
    if !shaped {
        return None;
    }
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()
}

/// Renewal instant from a known renewal date `date` (`YYYY-MM-DD`, taken at
/// 12:00 UTC): the date itself while it is still after `now_unix`, else the
/// first monthly repeat (day clamped to the month's end) strictly after it.
pub fn renewal_from_date(date: &str, now_unix: i64) -> Option<i64> {
    use chrono::{Datelike, NaiveDate, NaiveTime};

    let anchor = parse_renewal_date(date)?;
    let noon = NaiveTime::from_hms_opt(12, 0, 0)?;
    let first = anchor.and_time(noon).and_utc().timestamp();
    if first > now_unix {
        return Some(first);
    }
    let base = i64::from(anchor.year()) * 12 + i64::from(anchor.month0());
    let now_month = chrono::DateTime::from_timestamp(now_unix, 0)
        .map(|now| i64::from(now.year()) * 12 + i64::from(now.month0()))?;
    // The anchor has passed: the repeat in now's month, or the one after it.
    let start = (now_month - base).max(1);
    for months in start..start + 3 {
        let index = base + months;
        let year = i32::try_from(index.div_euclid(12)).ok()?;
        let month = u32::try_from(index.rem_euclid(12)).ok()? + 1;
        let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
        let last_day = NaiveDate::from_ymd_opt(next_year, next_month, 1)?.pred_opt()?.day();
        let day = NaiveDate::from_ymd_opt(year, month, anchor.day().min(last_day))?;
        let instant = day.and_time(noon).and_utc().timestamp();
        if instant > now_unix {
            return Some(instant);
        }
    }
    None
}

/// File in a profile folder that holds a manual renewal date. Anthropic keeps
/// `subscriptionCreatedAt` on a plan upgrade although the billing cycle
/// restarts, so the derived date can be wrong.
pub const RENEWAL_FILE: &str = "renewal.json";

/// Where the renewal date of a profile comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenewalSource {
    /// renewal.json, set for the subscription account.json describes now.
    Override,
    /// renewal.json exists but was set for another subscription: ignored.
    Stale,
    /// No usable override; derived from account.json.
    Derived,
    /// No date at all.
    None,
}

impl RenewalSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Stale => "stale",
            Self::Derived => "derived",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewalState {
    /// The stored override date, when renewal.json holds one.
    pub renews_on: Option<String>,
    pub source: RenewalSource,
    /// The renewal instant in force (unix seconds).
    pub until: Option<i64>,
}

/// Renewal from account.json alone: Stripe renews a monthly plan on its
/// creation day; other billing has no date Claude keeps locally.
fn derived_renewal(account: &Value, now: i64) -> Option<i64> {
    (account["billingType"].as_str() == Some("stripe_subscription"))
        .then(|| account["subscriptionCreatedAt"].as_str())
        .flatten()
        .and_then(|created| next_renewal(created, now))
}

/// The renewal date of the profile in `dir` whose account.json is `account`:
/// a renewal.json override when it parses and was set for the same
/// `subscriptionCreatedAt`, else the date derived from account.json.
pub fn renewal_state(dir: &std::path::Path, account: &Value, now: i64) -> RenewalState {
    let stored = std::fs::read(dir.join(RENEWAL_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|stored| {
            let date = stored["renewsOn"].as_str()?.to_owned();
            parse_renewal_date(&date)?;
            Some((date, stored["subscriptionCreatedAt"].clone()))
        });
    let derived = derived_renewal(account, now);
    match stored {
        Some((date, created)) if created == account["subscriptionCreatedAt"] => RenewalState {
            until: renewal_from_date(&date, now),
            renews_on: Some(date),
            source: RenewalSource::Override,
        },
        Some((date, _)) => RenewalState {
            renews_on: Some(date),
            source: RenewalSource::Stale,
            until: derived,
        },
        None => RenewalState {
            renews_on: None,
            source: if derived.is_some() { RenewalSource::Derived } else { RenewalSource::None },
            until: derived,
        },
    }
}

fn read_account(dir: &std::path::Path) -> Result<Value> {
    let path = dir.join("account.json");
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

/// `renewal_state` of the profile folder `dir`, now.
pub fn read_renewal_state(dir: &std::path::Path) -> Result<RenewalState> {
    Ok(renewal_state(dir, &read_account(dir)?, crate::auth::now_unix_secs()))
}

/// Store `date` (`YYYY-MM-DD`) as the renewal date of the profile in `dir`,
/// tied to the subscription account.json describes now.
pub fn write_renewal_override(dir: &std::path::Path, date: &str) -> Result<()> {
    if parse_renewal_date(date).is_none() {
        anyhow::bail!("invalid date '{date}': expected a real date as YYYY-MM-DD");
    }
    let account = read_account(dir)?;
    let stored = serde_json::json!({
        "renewsOn": date,
        "subscriptionCreatedAt": account["subscriptionCreatedAt"].clone(),
    });
    let bytes = serde_json::to_vec_pretty(&stored)?;
    crate::auth::atomic_write_private(&dir.join(RENEWAL_FILE), &bytes)
}

/// Remove the renewal override of the profile in `dir`; none is not an error.
pub fn clear_renewal_override(dir: &std::path::Path) -> Result<()> {
    let path = dir.join(RENEWAL_FILE);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {}", path.display())),
    }
}

/// Short plan name from the organization's rate-limit tier and type.
pub fn plan_label(
    rate_limit_tier: Option<&str>,
    organization_type: Option<&str>,
    subscription_type: Option<&str>,
) -> String {
    let tier = rate_limit_tier.unwrap_or("");
    if tier.ends_with("max_5x") {
        "max5x".to_owned()
    } else if tier.ends_with("max_20x") {
        "max20x".to_owned()
    } else if organization_type == Some("claude_pro") || subscription_type == Some("pro") {
        "pro".to_owned()
    } else {
        subscription_type.filter(|value| !value.is_empty()).unwrap_or("--").to_owned()
    }
}

/// Identity of a saved Claude account, read from the profile's account.json
/// and credentials.json.
#[derive(Debug, Default, Clone)]
pub struct AccountInfo {
    pub email: Option<String>,
    pub plan_type: Option<String>,
    pub account_id: Option<String>,
    pub workspace_name: Option<String>,
    /// End of the current paid period (unix seconds), when known.
    pub subscription_until: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    Free,
    Go,
    Plus,
    ProLite,
    Pro,
    Team,
    Business,
    Enterprise,
    Edu,
    Unknown,
}

impl PlanKind {
    pub fn from_wire(plan_type: Option<&str>) -> Self {
        match plan_type {
            Some("free") => Self::Free,
            Some("go") => Self::Go,
            Some("plus") => Self::Plus,
            Some("prolite") => Self::ProLite,
            Some("pro") => Self::Pro,
            Some("team") => Self::Team,
            Some("self_serve_business_usage_based" | "business") => Self::Business,
            Some("enterprise_cbp_usage_based" | "enterprise") => Self::Enterprise,
            Some("education" | "edu") => Self::Edu,
            _ => Self::Unknown,
        }
    }

    fn display_name(self, raw: Option<&str>) -> String {
        match self {
            Self::Free => "Free".to_string(),
            Self::Go => "Go".to_string(),
            Self::Plus => "Plus".to_string(),
            Self::ProLite => "Pro 5×".to_string(),
            Self::Pro => "Pro 20×".to_string(),
            Self::Team => "Team".to_string(),
            Self::Business => "Business".to_string(),
            Self::Enterprise => "Enterprise".to_string(),
            Self::Edu => "Edu".to_string(),
            Self::Unknown => raw.unwrap_or("?").to_string(),
        }
    }
}

impl AccountInfo {
    pub fn plan_label(&self) -> String {
        self.plan_label_with(self.plan_type.as_deref())
    }

    /// Same as `plan_label` but with an overridden plan type (e.g. from API response).
    pub fn plan_label_with(&self, plan_type: Option<&str>) -> String {
        let base = PlanKind::from_wire(plan_type).display_name(plan_type);
        if let Some(name) = &self.workspace_name
            && !name.is_empty()
        {
            return format!("{base} - {name}");
        }
        base
    }

    pub fn is_free(&self) -> bool {
        matches!(self.plan_type.as_deref(), Some("free") | None)
    }

    pub fn is_team(&self) -> bool {
        matches!(self.plan_type.as_deref(), Some("team")) || self.workspace_name.is_some()
    }
}

/// How close the end of the paid period is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryLevel {
    Unknown,
    Ok,
    /// Ends within a week.
    Soon,
    /// The recorded end is in the past.
    Past,
    /// The subscription is canceled or its payment failed.
    Bad,
}

/// Table cell for "Plan until": the renewal date, or the end date of a
/// canceled plan, or `past due`. Pro plans may be yearly, so their date is
/// only approximate and gets a `~`.
pub fn plan_until_label(
    until: Option<i64>,
    now: i64,
    subscription_status: Option<&str>,
    plan: Option<&str>,
) -> (String, ExpiryLevel) {
    let (text, level) = subscription_label(until, now);
    let approx = plan == Some("pro") && until.is_some_and(|until| until > now);
    let text = if approx { format!("~{text}") } else { text };
    match subscription_status {
        Some("past_due") => ("past due".into(), ExpiryLevel::Bad),
        Some("canceled") if until.is_some_and(|until| until > now) => {
            let date = text.split(" (").next().unwrap_or(&text);
            (format!("ends {date}"), ExpiryLevel::Bad)
        }
        Some("canceled") => ("canceled".into(), ExpiryLevel::Bad),
        _ => (text, level),
    }
}

/// Age of a reading that is older than the cache would have kept, e.g.
/// `4m ago`; `None` for a fresh one.
pub fn stale_age_label(fetched_at: Option<i64>, now: i64) -> Option<String> {
    let age = now - fetched_at?;
    let ttl = i64::try_from(crate::config::get().cache.ttl).unwrap_or(i64::MAX);
    if age <= ttl.saturating_add(5) {
        return None;
    }
    Some(match age {
        0..=3599 => format!("{}m ago", (age / 60).max(1)),
        3600..=86_399 => format!("{}h ago", age / 3600),
        _ => format!("{}d ago", age / 86_400),
    })
}

/// Short text for a table cell, e.g. `10-11 (5d)`, plus its urgency.
pub fn subscription_label(until: Option<i64>, now: i64) -> (String, ExpiryLevel) {
    let Some(until) = until else {
        return ("--".into(), ExpiryLevel::Unknown);
    };
    if until <= now {
        return ("lapsed?".into(), ExpiryLevel::Past);
    }
    let days = (until - now + 86_399) / 86_400;
    let date = chrono::DateTime::from_timestamp(until, 0)
        .map(|utc| utc.with_timezone(&chrono::Local).format("%m-%d").to_string())
        .unwrap_or_else(|| "--".into());
    let level = if days <= 7 { ExpiryLevel::Soon } else { ExpiryLevel::Ok };
    (format!("{date} ({days}d)"), level)
}

#[derive(Clone)]
pub struct Profile {
    pub alias: String,
    pub dir: PathBuf,
    pub info: AccountInfo,
}

/// Saved profiles in `list` order. A profile that cannot be read is skipped
/// with a warning so one broken folder does not hide the others.
pub fn profiles() -> Result<Vec<Profile>> {
    let mut found = Vec::new();
    for alias in crate::profile::list_profiles()? {
        match read_profile(&alias) {
            Ok(profile) => found.push(profile),
            Err(error) => eprintln!(
                "{}",
                crate::color::warn(&format!("Warning: skipping profile '{alias}': {error:#}"))
            ),
        }
    }
    Ok(found)
}

pub fn read_profile(alias: &str) -> Result<Profile> {
    let dir = crate::auth::profiles_dir()?.join(alias);
    let read = |name: &str| -> Result<Value> {
        let path = dir.join(name);
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
    };
    let account = read("account.json")?;
    let credentials = read("credentials.json")?;
    let label = plan_label(
        account["organizationRateLimitTier"].as_str(),
        account["organizationType"].as_str(),
        credentials["claudeAiOauth"]["subscriptionType"].as_str(),
    );
    // A manual override (renewal.json) wins over the date derived from
    // account.json while it belongs to the same subscription.
    let subscription_until = renewal_state(&dir, &account, crate::auth::now_unix_secs()).until;
    Ok(Profile {
        alias: alias.to_owned(),
        dir,
        info: AccountInfo {
            email: account["emailAddress"].as_str().map(str::to_owned),
            account_id: Some(
                account["accountUuid"]
                    .as_str()
                    .context("account.json has no accountUuid")?
                    .to_owned(),
            ),
            plan_type: (label != "--").then_some(label),
            subscription_until,
            ..Default::default()
        },
    })
}

/// The profile whose account is the live Claude login. Repairs the `current`
/// marker when it names another profile.
pub fn active_alias(profiles: &[Profile], live: Option<&LiveAccount>) -> Result<Option<String>> {
    let marker = crate::profile::read_current();
    let matches = |p: &&Profile| {
        live.is_some_and(|live| p.info.account_id.as_deref() == Some(live.owner_uuid()))
    };
    let active = profiles
        .iter()
        .filter(matches)
        .find(|p| p.alias == marker)
        .or_else(|| profiles.iter().find(matches))
        .map(|p| p.alias.clone());
    if let Some(alias) = &active {
        if alias != &marker {
            crate::auth::atomic_write_private(&crate::auth::current_file()?, alias.as_bytes())?;
        }
    }
    Ok(active)
}

/// The alias of the saved profile whose account is the live Claude login, read
/// quietly (no warnings for broken profile folders) for the TUI and `auto`.
pub fn current_active() -> Option<String> {
    let live = claude_store::read_live(&paths().ok()?).ok().flatten();
    let profiles: Vec<Profile> = crate::profile::list_profiles()
        .ok()?
        .iter()
        .filter_map(|alias| read_profile(alias).ok())
        .collect();
    active_alias(&profiles, live.as_ref()).ok().flatten()
}

/// Usage for one saved profile by alias: the active account (by live
/// accountUuid) is read with the live token, every other one with its saved
/// token. `force` skips the usage cache.
pub async fn fetch_alias(alias: &str, force: bool) -> Result<UsageInfo, UsageError> {
    let failed = |summary: &str, error: anyhow::Error| UsageError {
        summary: summary.to_owned(),
        detail: format!("{error:#}"),
    };
    let profile = read_profile(alias).map_err(|e| failed("profile unreadable", e))?;
    let live = paths()
        .and_then(|paths| claude_store::read_live(&paths))
        .map_err(|e| failed("Claude login unreadable", e))?;
    let live_oauth = live
        .as_ref()
        .filter(|live| profile.info.account_id.as_deref() == Some(live.owner_uuid()))
        .map(|live| &live.oauth);
    fetch(&profile, live_oauth, force).await
}

/// Why `usage_and_token` failed: before any request (lock, login unreadable),
/// or in the API call itself.
enum TokenStepError {
    Local(UsageError),
    Api(ApiError),
}

/// Fresh usage for one profile and the access token that was accepted. The
/// token step of `fetch` and `claim_reset`: `live_oauth` is Some only for the
/// active profile, which is read with the live token and never refreshed from
/// here; any other profile is asked with its saved token first and refreshed,
/// under the app lock, only when the usage endpoint refuses that token (401).
async fn usage_and_token(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    profile: &Profile,
    live_oauth: Option<&Value>,
) -> Result<(ClaudeUsage, String), TokenStepError> {
    use crate::claude_api::{fetch_usage, refresh_and_fetch, stored_access_token};

    let local = |summary: &str, detail: String| {
        TokenStepError::Local(UsageError { summary: summary.into(), detail })
    };
    if let Some(live) = live_oauth {
        return crate::claude_api::usage_and_token_for_profile(
            client,
            endpoints,
            &profile.dir,
            true,
            Some(live),
        )
        .await
        .map_err(TokenStepError::Api);
    }
    // No lock for the first request: a token the server accepts needs no refresh.
    let first = stored_access_token(&profile.dir).map_err(TokenStepError::Api)?;
    match fetch_usage(client, endpoints, &first).await {
        Ok(usage) => return Ok((usage, first)),
        Err(ApiError::Unauthorized) => {}
        Err(error) => return Err(TokenStepError::Api(error)),
    }
    // `auto` and the TUI may run in other processes: hold the app lock while a
    // rotated token is refreshed and written, so a switch in another process
    // never activates a token this one has just replaced.
    let _refresh_lock = tokio::task::spawn_blocking(crate::profile::lock_live_auth)
        .await
        .map_err(|e| local("lock failed", e.to_string()))?
        .map_err(|e| local("another switch is running", format!("{e:#}")))?;
    // Another process may have refreshed this profile since the first request:
    // try its new token once instead of spending the refresh token again.
    let current = stored_access_token(&profile.dir).map_err(TokenStepError::Api)?;
    if current != first {
        return fetch_usage(client, endpoints, &current)
            .await
            .map(|usage| (usage, current))
            .map_err(TokenStepError::Api);
    }
    // Another process may have switched to this profile between the caller's
    // "inactive" decision and the lock: re-read the live login now and, when it
    // is this account, read it with the live token instead of refreshing.
    let rechecked = paths()
        .and_then(|paths| claude_store::read_live(&paths))
        .map_err(|e| local("Claude login unreadable", format!("{e:#}")))?
        .filter(|live| profile.info.account_id.as_deref() == Some(live.owner_uuid()))
        .map(|live| live.oauth);
    if let Some(live) = rechecked {
        return crate::claude_api::usage_and_token_for_profile(
            client,
            endpoints,
            &profile.dir,
            true,
            Some(&live),
        )
        .await
        .map_err(TokenStepError::Api);
    }
    refresh_and_fetch(client, endpoints, &profile.dir)
        .await
        .map_err(TokenStepError::Api)
}

/// Usage for one profile. `live_oauth` is Some only for the active profile,
/// which is read with the live token and never refreshed from here.
pub async fn fetch(
    profile: &Profile,
    live_oauth: Option<&Value>,
    force: bool,
) -> Result<UsageInfo, UsageError> {
    if !force {
        if let Some(cached) = crate::cache::get(&profile.alias) {
            return Ok(cached);
        }
    }
    // A 429 pauses this alias: no request until Retry-After has passed.
    if let Some(left_ms) = crate::cache::pause_left_ms(&profile.alias) {
        return paused_answer(&profile.alias, left_ms);
    }
    let client = crate::auth::build_http_client().map_err(|e| UsageError {
        summary: "HTTP client error".into(),
        detail: e.to_string(),
    })?;
    let endpoints = endpoints();
    let (raw, token) = match usage_and_token(&client, &endpoints, profile, live_oauth).await {
        Ok(fetched) => fetched,
        Err(TokenStepError::Local(error)) => return Err(error),
        Err(TokenStepError::Api(ApiError::RateLimited { retry_after })) => {
            let wait = retry_after.map_or(DEFAULT_RETRY_AFTER_SECS, |after| after.as_secs());
            let wait_ms = i64::try_from(wait.min(MAX_RETRY_AFTER_SECS) * 1000).unwrap_or(0);
            crate::cache::pause_for_ms(&profile.alias, wait_ms);
            return paused_answer(&profile.alias, wait_ms);
        }
        Err(TokenStepError::Api(error)) => return Err(usage_error(error)),
    };
    let mut usage = usage_info(raw);
    crate::cache::put(&profile.alias, &usage);
    // Same token, at most every 6 h; a failure never fails the row, and the
    // token is never refreshed for it.
    if crate::cache::profile_status_due(&profile.alias) {
        let status = crate::claude_api::fetch_profile(&client, &endpoints, &token)
            .await
            .ok()
            .and_then(|status| status.subscription_status);
        crate::cache::put_profile_status(&profile.alias, status);
    }
    usage.subscription_status = crate::cache::profile_status(&profile.alias);
    Ok(usage)
}

/// Use one reset of the profile's next usable grant, found in fresh usage. The
/// active profile is read with the live token and never refreshed (an expired
/// one is refused); another one gets its token like `fetch` does. Every
/// failure before the claim is sent is `Rejected`: no reset was spent.
pub async fn claim_reset(alias: &str, request_id: &str) -> Result<ResetClaim, ClaimError> {
    let rejected = |what: &str, detail: String| {
        ClaimError::Rejected(ApiError::BadResponse(format!("{what}: {detail}")))
    };
    let profile = read_profile(alias).map_err(|e| rejected("profile unreadable", format!("{e:#}")))?;
    let live = paths()
        .and_then(|paths| claude_store::read_live(&paths))
        .map_err(|e| rejected("Claude login unreadable", format!("{e:#}")))?
        .filter(|live| profile.info.account_id.as_deref() == Some(live.owner_uuid()));
    let organization = live
        .as_ref()
        .and_then(|live| live.owner_organization_uuid().map(str::to_owned))
        .or_else(|| {
            std::fs::read(profile.dir.join("account.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|account| account["organizationUuid"].as_str().map(str::to_owned))
        })
    .filter(|organization| !organization.is_empty())
    .ok_or_else(|| rejected("no organization", format!("{alias} has no organization uuid")))?;
    let client = crate::auth::build_http_client()
        .map_err(|e| rejected("HTTP client error", e.to_string()))?;
    let endpoints = endpoints();
    let (usage, token) = usage_and_token(&client, &endpoints, &profile, live.as_ref().map(|l| &l.oauth))
        .await
        .map_err(|error| match error {
            TokenStepError::Api(error) => ClaimError::Rejected(error),
            TokenStepError::Local(error) => rejected(&error.summary, error.detail),
        })?;
    let grant = crate::claude_api::usable_reset_grant(
        usage.reset_grants.as_deref(),
        usage.next_reset_grant.as_deref(),
        crate::auth::now_unix_secs(),
    )
    .ok_or_else(|| rejected("no reset", format!("{alias} has no usable reset")))?;
    crate::claude_api::claim_reset_grant(
        &client,
        &endpoints,
        &token,
        &organization,
        &grant.id,
        request_id,
    )
    .await
}

/// Retry-After when the 429 carries none, and the longest pause honored.
const DEFAULT_RETRY_AFTER_SECS: u64 = 300;
const MAX_RETRY_AFTER_SECS: u64 = 86_400;

/// The answer while an alias is paused after a 429: its last good reading
/// (with its own old time), else an error that says how long to wait.
fn paused_answer(alias: &str, left_ms: i64) -> Result<UsageInfo, UsageError> {
    if let Some(last) = crate::cache::last_good(alias) {
        return Ok(last);
    }
    let seconds = (left_ms + 999) / 1000;
    Err(UsageError {
        summary: format!("rate limited; retry in {seconds}s"),
        detail: format!("Claude usage: rate limited, next request allowed in {seconds}s"),
    })
}

/// Usage for every profile, in the same order, fetched concurrently.
pub async fn fetch_all(
    profiles: &[Profile],
    active: Option<&str>,
    live: Option<&LiveAccount>,
    force: bool,
) -> Vec<Result<UsageInfo, UsageError>> {
    let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(
        crate::config::get().network.max_concurrent,
    ));
    let mut tasks = tokio::task::JoinSet::new();
    for (idx, profile) in profiles.iter().enumerate() {
        let profile = profile.clone();
        let live_oauth = live
            .filter(|live| {
                active == Some(profile.alias.as_str())
                    && profile.info.account_id.as_deref() == Some(live.owner_uuid())
            })
            .map(|live| live.oauth.clone());
        let semaphore = semaphore.clone();
        tasks.spawn(async move {
            let _permit = semaphore.acquire_owned().await;
            (idx, fetch(&profile, live_oauth.as_ref(), force).await)
        });
    }
    let mut results: Vec<Result<UsageInfo, UsageError>> = profiles
        .iter()
        .map(|_| {
            Err(UsageError {
                summary: "unknown".into(),
                detail: "usage result missing".into(),
            })
        })
        .collect();
    while let Some(task) = tasks.join_next().await {
        match task {
            Ok((idx, result)) => results[idx] = result,
            Err(error) => tracing::warn!("usage worker failed: {error}"),
        }
    }
    results
}
