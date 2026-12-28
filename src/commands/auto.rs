//! `auto`: watch the active account's quota and swap to a better one before
//! Claude Code hits its usage limit (the claude-swap `cswap auto` model).

use super::profile::{score_profile_candidates};
use crate::tokens::journal;
use crate::{auth, cache, claude_store, claude_usage, color, config, profile, usage};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Exit codes for `auto --once`, so cron and scripts can branch on the result.
pub(crate) const EXIT_SWITCHED: i32 = 0;
pub(crate) const EXIT_NOTHING_TO_DO: i32 = 2;
pub(crate) const EXIT_BLOCKED: i32 = 3;

/// A paused (429) account's last reading is still trusted while younger than this.
pub(crate) const STALE_OK_SECS: i64 = 300;

/// How fresh an account's reading is this tick.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct ReadState {
    /// Its usage requests are paused after a 429.
    pub paused: bool,
    /// When its reading was taken (`UsageInfo.fetched_at`); None = no reading.
    pub fetched_at: Option<i64>,
}

/// The active account is blind: paused, and its reading is older than
/// `STALE_OK_SECS` (or there is none).
pub(crate) fn active_blind(s: ReadState, now: i64) -> bool {
    s.paused && s.fetched_at.is_none_or(|t| now - t > STALE_OK_SECS)
}

/// A peer was read during this tick and is not paused.
pub(crate) fn verified(s: ReadState, tick_start: i64) -> bool {
    !s.paused && s.fetched_at.is_some_and(|t| t >= tick_start)
}

/// An account left while blind stays untrusted until it is read again after
/// `left_at` (and is not paused).
pub(crate) fn still_untrusted(s: ReadState, left_at: i64) -> bool {
    s.paused || s.fetched_at.is_none_or(|t| t <= left_at)
}

/// The last switch is less than `cooldown` before `now` (seconds). A switch
/// after `now` (the clock moved back) is ignored.
pub(crate) fn in_cooldown(last_switch_ts: Option<f64>, now: f64, cooldown: Duration) -> bool {
    last_switch_ts.is_some_and(|ts| ts <= now && now - ts < cooldown.as_secs_f64())
}

/// When the live account was last switched, by anyone, at or before `now`
/// (seconds), from the switch journal.
fn last_journal_switch(now: f64) -> Option<f64> {
    let switches = journal::read(&auth::app_home().ok()?);
    switches.iter().map(|s| s.ts).rfind(|ts| *ts <= now)
}

/// Why `auto` switches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Trigger {
    /// The active account reached the threshold.
    Proactive,
    /// The active account is at its limit (or at 100%).
    AtLimit,
    /// The active account is blind and a verified account has room.
    ActiveStale,
}

impl Trigger {
    fn as_str(self) -> &'static str {
        match self {
            Trigger::Proactive => "proactive",
            Trigger::AtLimit => "at-limit",
            Trigger::ActiveStale => "active-stale",
        }
    }
}

/// What `auto` knows this tick about how fresh each reading is.
pub(crate) struct Blind<'a> {
    pub active: ReadState,
    pub peers: &'a HashMap<String, ReadState>,
    /// Aliases left while blind and not read again since.
    pub untrusted: &'a HashSet<String>,
    pub now: i64,
    pub tick_start: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct AutoOptions {
    /// Switch away once the active account's 5h or 7d window reaches this percent.
    pub threshold: f64,
    /// A target must be at least this many points below the active account.
    pub margin: f64,
    pub interval: Duration,
    pub cooldown: Duration,
    pub once: bool,
    pub dry_run: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Decision {
    /// Active account is under the threshold.
    Stay { pressure: f64 },
    /// Switch to `alias`.
    Switch {
        alias: String,
        from_pressure: f64,
        to_pressure: f64,
        trigger: Trigger,
    },
    /// Active account is over the threshold and no account is a viable target.
    Blocked { pressure: f64 },
    /// Active account is blind and under the line: wait for its reading to
    /// come back before moving.
    StaleWait { detail: String },
    /// Active account is blind and no account has a recent reading with room.
    NoVerifiedTarget { detail: String },
}

/// `auto --once` exit code for a decision (a switch that is applied).
pub(crate) fn decision_exit_code(d: &Decision) -> i32 {
    match d {
        Decision::Switch { .. } => EXIT_SWITCHED,
        Decision::Blocked { .. } => EXIT_BLOCKED,
        Decision::Stay { .. } | Decision::StaleWait { .. } | Decision::NoVerifiedTarget { .. } => {
            EXIT_NOTHING_TO_DO
        }
    }
}

/// The busier of the two quota windows, as a used percent.
pub(crate) fn pressure(c: &usage::Candidate) -> f64 {
    let five = if c.has_5h_data { c.used_5h } else { 0.0 };
    let seven = if c.has_7d_data { c.used_7d } else { 0.0 };
    five.max(seven)
}

/// Pure decision with every reading fresh (no pause, nothing untrusted).
#[cfg(test)]
pub(crate) fn decide(
    current: &str,
    ranked: &[(usage::Candidate, f64)],
    limited_now: bool,
    opts: &AutoOptions,
    safety_7d: f64,
) -> Decision {
    let (peers, untrusted) = (HashMap::new(), HashSet::new());
    let blind = Blind {
        active: ReadState::default(),
        peers: &peers,
        untrusted: &untrusted,
        now: 0,
        tick_start: 0,
    };
    decide_blind(current, ranked, limited_now, opts, safety_7d, &blind)
}

/// "5h 50% read 6m ago, usage refresh rate-limited": the busier window of the
/// active account's frozen reading, or "no current reading, ...".
fn blind_reading(cur: Option<&usage::Candidate>, active: ReadState, now: i64) -> String {
    match (cur, active.fetched_at) {
        (Some(c), Some(t)) => {
            let five = if c.has_5h_data { c.used_5h } else { 0.0 };
            let seven = if c.has_7d_data { c.used_7d } else { 0.0 };
            let (label, pct) = if seven > five { ("7d", seven) } else { ("5h", five) };
            let mins = (now - t).max(0) / 60;
            format!("{label} {pct:.0}% read {mins}m ago, usage refresh rate-limited")
        }
        _ => "no current reading, usage refresh rate-limited".to_string(),
    }
}

/// Pure decision. `ranked` is the scored pool, best first (see
/// `score_profile_candidates`), and may include the active account.
///
/// A blind active account under the line waits `STALE_OK_SECS + 2 * interval`
/// from its reading, then moves only to a verified account (read this tick,
/// not paused, eligible, `pressure <= threshold - margin`); its own frozen
/// number is never compared. A frozen reading at or over the line, or
/// `limited_now`, goes through the normal path at once. The normal path never
/// lands on an untrusted alias except to escape a limit.
pub(crate) fn decide_blind(
    current: &str,
    ranked: &[(usage::Candidate, f64)],
    limited_now: bool,
    opts: &AutoOptions,
    safety_7d: f64,
    blind: &Blind,
) -> Decision {
    let cur = ranked.iter().find(|(c, _)| c.alias == current).map(|(c, _)| c);
    let cur_pressure = cur.map(pressure).unwrap_or(0.0);
    let cur_pressure = if limited_now {
        cur_pressure.max(100.0)
    } else {
        cur_pressure
    };

    if cur_pressure < opts.threshold && active_blind(blind.active, blind.now) {
        let reading = blind_reading(cur, blind.active, blind.now);
        let grace = STALE_OK_SECS + 2 * i64::try_from(opts.interval.as_secs()).unwrap_or(i64::MAX / 4);
        // No reading at all: nothing to wait for, look for a landing now.
        if let Some(t) = blind.active.fetched_at {
            let age = blind.now - t;
            if age < grace {
                return Decision::StaleWait {
                    detail: format!(
                        "{reading}; waiting {}s more before moving to an account with a recent reading",
                        grace - age
                    ),
                };
            }
        }
        let target = ranked.iter().find(|(c, _)| {
            c.alias != current
                && blind
                    .peers
                    .get(&c.alias)
                    .is_some_and(|s| verified(*s, blind.tick_start))
                && usage::is_candidate_eligible(c, safety_7d)
                && pressure(c) <= opts.threshold - opts.margin
        });
        return match target {
            Some((c, _)) => Decision::Switch {
                alias: c.alias.clone(),
                from_pressure: cur_pressure,
                to_pressure: pressure(c),
                trigger: Trigger::ActiveStale,
            },
            None => Decision::NoVerifiedTarget {
                detail: format!(
                    "{reading}; staying: no other account has a recent reading with room to spare"
                ),
            },
        };
    }

    if cur_pressure < opts.threshold {
        return Decision::Stay {
            pressure: cur_pressure,
        };
    }
    let at_limit = limited_now || cur_pressure >= 100.0;
    let target = ranked.iter().find(|(c, _)| {
        c.alias != current
            && (at_limit || !blind.untrusted.contains(&c.alias))
            && usage::is_candidate_eligible(c, safety_7d)
            && pressure(c) < opts.threshold
            && pressure(c) + opts.margin <= cur_pressure
    });
    match target {
        Some((c, _)) => Decision::Switch {
            alias: c.alias.clone(),
            from_pressure: cur_pressure,
            to_pressure: pressure(c),
            trigger: if at_limit {
                Trigger::AtLimit
            } else {
                Trigger::Proactive
            },
        },
        None => Decision::Blocked {
            pressure: cur_pressure,
        },
    }
}

fn emit(opts: &AutoOptions, event: &str, detail: serde_json::Value, text: String) {
    if opts.json {
        let mut obj = serde_json::json!({ "event": event, "at": auth::now_unix_secs() });
        if let (Some(o), Some(d)) = (obj.as_object_mut(), detail.as_object()) {
            o.extend(d.clone());
        }
        println!("{obj}");
    } else {
        println!("{text}");
    }
}

/// The scored pool and how fresh each account's reading is.
struct Pool {
    ranked: Vec<(usage::Candidate, f64)>,
    states: HashMap<String, ReadState>,
}

/// Fetch usage for every profile (forced: a switch decision must not run on a
/// stale cache) and rank them. A paused alias answers with its last good
/// reading and its old time; its pause is checked after its fetch.
async fn rank_pool() -> Result<Pool> {
    let live = claude_usage::paths().and_then(|paths| claude_store::read_live(&paths))?;
    let profiles = claude_usage::profiles()?;
    let active = claude_usage::active_alias(&profiles, live.as_ref())?;
    let results =
        claude_usage::fetch_all(&profiles, active.as_deref(), live.as_ref(), true).await;
    let mut fetched = Vec::new();
    let mut states = HashMap::new();
    for (p, result) in profiles.iter().zip(results) {
        let paused = cache::pause_left_ms(&p.alias).is_some();
        let fetched_at = match result {
            Ok(u) => {
                let at = u.fetched_at;
                fetched.push((p.alias.clone(), u));
                at
            }
            Err(e) => {
                tracing::warn!("[{}] usage fetch failed during auto-swap: {e}", p.alias);
                None
            }
        };
        states.insert(p.alias.clone(), ReadState { paused, fetched_at });
    }
    let cfg = config::get();
    let ranked = score_profile_candidates(
        fetched,
        auth::now_unix_secs(),
        cfg.use_cfg.safety_margin_7d,
        cfg.use_cfg.team_priority,
    )
    .into_iter()
    .map(|(c, _, s)| (c, s))
    .collect();
    Ok(Pool { ranked, states })
}

/// How fresh an alias's stored reading is, from the cache alone (no request).
fn cached_state(alias: &str) -> ReadState {
    ReadState {
        paused: cache::pause_left_ms(alias).is_some(),
        fetched_at: cache::last_good(alias).and_then(|u| u.fetched_at),
    }
}

/// Aliases left while blind that have been read again (not paused, read after
/// they were left) are trusted again. `states` holds this tick's readings; an
/// alias not in it is judged on its stored reading.
fn prune_untrusted(
    untrusted: &mut HashSet<String>,
    left_at: &mut HashMap<String, i64>,
    states: &HashMap<String, ReadState>,
) {
    untrusted.retain(|alias| {
        let state = states.get(alias).copied().unwrap_or_else(|| cached_state(alias));
        let keep = still_untrusted(state, left_at.get(alias).copied().unwrap_or(i64::MAX));
        if !keep {
            left_at.remove(alias);
        }
        keep
    });
}

/// One check-and-maybe-switch decision (nothing is switched here).
/// `current` is the profile of the live Claude account. `untrusted` and
/// `left_at` are the aliases left while blind; ones read again are dropped.
pub(crate) async fn tick(
    opts: &AutoOptions,
    current: &str,
    untrusted: &mut HashSet<String>,
    left_at: &mut HashMap<String, i64>,
) -> Result<Decision> {
    let cfg = config::get();
    let safety_7d = cfg.use_cfg.safety_margin_7d;
    let tick_start = auth::now_unix_secs();

    // A paused active alias answers with its last good reading. With none,
    // the fetch fails with "rate limited; retry in Ns": that is a blind
    // active account with no reading, not an error.
    let (live, active) = match usage::fetch_usage_retried_force(current).await {
        Ok(u) => {
            let state = ReadState {
                paused: cache::pause_left_ms(current).is_some(),
                fetched_at: u.fetched_at,
            };
            (Some(u), state)
        }
        Err(_) if cache::pause_left_ms(current).is_some() => (
            None,
            ReadState {
                paused: true,
                fetched_at: None,
            },
        ),
        Err(e) => anyhow::bail!("usage check for '{current}' failed: {}", e.summary),
    };
    let limited_now = live.as_ref().is_some_and(|u| u.account_limited);

    // Cheap pre-check on the active account alone: only fan out to the whole
    // pool when a switch is actually on the table. A blind active account
    // still inside its wait (`StaleWait`) does not fetch the pool either.
    let single = live.map_or_else(Vec::new, |u| {
        score_profile_candidates(
            vec![(current.to_string(), u)],
            auth::now_unix_secs(),
            safety_7d,
            cfg.use_cfg.team_priority,
        )
    });
    let pre: Vec<_> = single.iter().map(|(c, _, s)| (c.clone(), *s)).collect();
    let no_peers = HashMap::new();
    prune_untrusted(untrusted, left_at, &no_peers);
    let first = decide_blind(
        current,
        &pre,
        limited_now,
        opts,
        safety_7d,
        &Blind {
            active,
            peers: &no_peers,
            untrusted,
            now: auth::now_unix_secs(),
            tick_start,
        },
    );
    if matches!(first, Decision::Stay { .. } | Decision::StaleWait { .. }) {
        return Ok(first);
    }

    let pool = rank_pool().await?;
    prune_untrusted(untrusted, left_at, &pool.states);
    Ok(decide_blind(
        current,
        &pool.ranked,
        limited_now,
        opts,
        safety_7d,
        &Blind {
            active,
            peers: &pool.states,
            untrusted,
            now: auth::now_unix_secs(),
            tick_start,
        },
    ))
}

fn apply(current: &str, alias: &str) -> Result<bool> {
    // Compare-and-swap: bail if another process switched the live account.
    if !profile::switch_profile_if_current(current, alias)? {
        return Ok(false);
    }
    cache::set_last_used(alias)?;
    tracing::info!(
        action = "switch",
        alias,
        selection = "auto-swap",
        "account switched"
    );
    Ok(true)
}

pub(crate) async fn auto_cmd(opts: AutoOptions) -> Result<()> {
    if !opts.once && !opts.json {
        println!(
            "{}",
            color::success(&format!(
                "auto is running: switches accounts at {:.0}% (5h or 7d), checks every {}s.",
                opts.threshold,
                opts.interval.as_secs()
            ))
        );
        println!(
            "{}",
            color::dim("Leave this window open (you can minimize it). Stop with Ctrl+C or by closing the window.")
        );
    }
    let mut last_switch: Option<Instant> = None;
    let mut last_blocked = false;
    // Aliases left while blind (trigger ActiveStale), and when: the normal
    // path does not land on them until they are read again. Under `--once`
    // this starts (and stays) empty: one tick never leaves an alias and
    // then decides again.
    let mut untrusted: HashSet<String> = HashSet::new();
    let mut left_at: HashMap<String, i64> = HashMap::new();

    loop {
        let Some(current) = claude_usage::current_active() else {
            anyhow::bail!(
                "the live Claude account is not a saved profile; run `paper-claude-switch login` first"
            );
        };
        // The journal has every switch, manual ones too; our own `Instant`
        // still counts when the journal cannot be written.
        let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
        let cooling = last_switch.is_some_and(|t| t.elapsed() < opts.cooldown)
            || in_cooldown(last_journal_switch(now), now, opts.cooldown);

        let decision = match tick(&opts, &current, &mut untrusted, &mut left_at).await {
            Err(e) => {
                // Fail safe: keep the current account and retry next tick.
                emit(
                    &opts,
                    "error",
                    serde_json::json!({ "message": format!("{e:#}") }),
                    color::error(&format!("auto: {e:#}")),
                );
                if opts.once {
                    return Err(e);
                }
                None
            }
            Ok(decision) => Some(decision),
        };
        let exit = decision.as_ref().map_or(1, decision_exit_code);
        let code = match decision {
            None => None,
            Some(Decision::Stay { pressure }) => {
                last_blocked = false;
                emit(
                    &opts,
                    "ok",
                    serde_json::json!({ "alias": current, "pressure": pressure }),
                    color::dim(&format!("auto: '{current}' at {pressure:.0}%, staying")),
                );
                Some(exit)
            }
            Some(Decision::Blocked { pressure }) => {
                if !last_blocked || opts.once {
                    emit(
                        &opts,
                        "blocked",
                        serde_json::json!({ "alias": current, "pressure": pressure }),
                        color::warn(&format!(
                            "auto: '{current}' at {pressure:.0}% and no account is a viable target"
                        )),
                    );
                }
                last_blocked = true;
                Some(exit)
            }
            // Blind active account: neither is "blocked", so no 600 s back-off.
            Some(Decision::StaleWait { detail }) => {
                last_blocked = false;
                emit(
                    &opts,
                    "active-usage-stale",
                    serde_json::json!({ "alias": current, "detail": detail }),
                    color::dim(&format!("auto: '{current}' {detail}")),
                );
                Some(exit)
            }
            Some(Decision::NoVerifiedTarget { detail }) => {
                last_blocked = false;
                emit(
                    &opts,
                    "no-verified-target",
                    serde_json::json!({ "alias": current, "detail": detail }),
                    color::warn(&format!("auto: '{current}' {detail}")),
                );
                Some(exit)
            }
            Some(Decision::Switch {
                alias,
                from_pressure,
                to_pressure,
                trigger,
            }) => {
                last_blocked = false;
                let detail = serde_json::json!({
                    "from": current, "to": alias,
                    "from_pressure": from_pressure, "to_pressure": to_pressure,
                    "trigger": trigger.as_str(),
                    "dry_run": opts.dry_run,
                });
                let summary = format!(
                    "'{current}' ({from_pressure:.0}%) -> '{alias}' ({to_pressure:.0}%)"
                );
                if cooling {
                    emit(
                        &opts,
                        "cooldown",
                        detail,
                        color::dim(&format!("auto: want {summary} but in cooldown")),
                    );
                    Some(EXIT_NOTHING_TO_DO)
                } else if opts.dry_run {
                    emit(
                        &opts,
                        "would_switch",
                        detail,
                        format!("auto: would switch {summary}"),
                    );
                    Some(EXIT_NOTHING_TO_DO)
                } else {
                    // A failed switch (e.g. Claude Code holding the credentials
                    // file) keeps the loop alive like a failed tick: the store
                    // rolled back, so stay on `current` and retry next tick.
                    let applied = match apply(&current, &alias) {
                        Ok(applied) => Some(applied),
                        Err(e) if !opts.once => {
                            emit(
                                &opts,
                                "error",
                                serde_json::json!({
                                    "message": format!("switching to '{alias}': {e:#}")
                                }),
                                color::error(&format!(
                                    "auto: switching to '{alias}' failed, retrying next check: {e:#}"
                                )),
                            );
                            None
                        }
                        Err(e) => return Err(e),
                    };
                    match applied {
                        None => None,
                        Some(true) => {
                            last_switch = Some(Instant::now());
                            if trigger == Trigger::ActiveStale {
                                // Left blind: do not come back until it is read again.
                                untrusted.insert(current.clone());
                                left_at.insert(current.clone(), auth::now_unix_secs());
                            }
                            emit(
                                &opts,
                                "switched",
                                detail,
                                color::success(&format!("auto: switched {summary}")),
                            );
                            Some(exit)
                        }
                        Some(false) => {
                            emit(
                                &opts,
                                "raced",
                                detail,
                                color::dim("auto: active profile changed under us; re-checking"),
                            );
                            None
                        }
                    }
                }
            }
        };

        if opts.once {
            std::process::exit(code.unwrap_or(1));
        }

        // Exhausted pool: back off to a slower cadence instead of hammering the API.
        let wait = if last_blocked {
            opts.interval.max(Duration::from_secs(600))
        } else {
            opts.interval
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn stays_under_threshold() {
        let r = vec![(cand("a", 50.0, 10.0), 1.0), (cand("b", 0.0, 0.0), 2.0)];
        assert!(matches!(
            decide("a", &r, false, &opts(), 20.0),
            Decision::Stay { .. }
        ));
    }

    #[test]
    fn switches_to_best_when_over_threshold() {
        let r = vec![(cand("b", 10.0, 10.0), 2.0), (cand("a", 95.0, 10.0), 1.0)];
        match decide("a", &r, false, &opts(), 20.0) {
            Decision::Switch { alias, .. } => assert_eq!(alias, "b"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn blocked_when_every_other_account_is_also_hot() {
        let r = vec![(cand("a", 95.0, 10.0), 1.0), (cand("b", 92.0, 10.0), 2.0)];
        assert!(matches!(
            decide("a", &r, false, &opts(), 20.0),
            Decision::Blocked { .. }
        ));
    }

    #[test]
    fn hysteresis_blocks_marginal_candidates() {
        let mut o = opts();
        o.threshold = 80.0;
        let r = vec![(cand("a", 82.0, 0.0), 1.0), (cand("b", 75.0, 0.0), 2.0)];
        assert!(matches!(
            decide("a", &r, false, &o, 20.0),
            Decision::Blocked { .. }
        ));
    }

    #[test]
    fn seven_day_window_also_triggers() {
        let r = vec![(cand("a", 5.0, 93.0), 1.0), (cand("b", 5.0, 5.0), 2.0)];
        assert!(matches!(
            decide("a", &r, false, &opts(), 20.0),
            Decision::Switch { .. }
        ));
    }
}

#[cfg(test)]
#[path = "auto_blind_tests.rs"]
mod blind_tests;

#[cfg(test)]
#[path = "auto_cooldown_tests.rs"]
mod auto_cooldown_tests;
