# Work log

Append-only. Newest entries at the bottom.

---

## [2026-12-01] setup | docs/ wiki scaffolded

- Categories: concepts - architecture - subsystems - decisions - reference - operations - history
- Baseline commit: `327298d`
- Created: `docs/{CLAUDE,index,log}.md`, `raw/`, 4 `.claude/commands/docs-*`,
  and `.claude/scripts/docs-lint.py`

- Started in grow mode. Pages written from code: [[claude-api-identity]] (src/claude_api.rs), [[release]] (release workflow and version files).

## [2026-12-01] update | reset grants split into full and partial

- [[claude-api-identity]]: added the full vs partial (Fable) reset grant section.

## [2026-12-09] update | identity 2.1.337; v0.6.9

- [[claude-api-identity]]: changelog checked through 2.1.337, no credential, token or usage/reset endpoint change.

## [2026-12-10] update | identity 2.1.341; v0.6.10

- [[claude-api-identity]]: changelog checked through 2.1.341, no credential, token or usage/reset endpoint change. Note for switching users: since 2.1.339 Claude Code asks before continuing a session on a different account (`CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` turns it off; `claude -p` needs `--allow-account-switch`, rolling out in 2.1.341).

## [2026-12-10] update | `self-update` renamed to `update`; v0.6.11

- The command is `update` now; `self-update` stays a hidden alias in the binary and the npm launcher. Cargo and npm descriptions aligned.

## [2026-12-10] fix | tokens streams transcripts

- `src/tokens/transcript.rs` reads each transcript line by line (256 KiB `BufReader`), so memory follows the longest line, not the file; a trailing line with no `\n` is left for later.
- Lines are parsed into small typed records (no `serde_json::Value`, no prompt/reply text kept); a unit test checks parity with the former full parse. `refresh` saves the cache every ~256 MB read.

## [2026-12-10] port | launch passes the account-dialog switches

- Port of upstream claude-swap 5cfab49, made active in code: `launch` starts `claude` with `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` (a value the user set wins) and, only for `-p`/`--print` runs, probes `claude --version` once; `--allow-account-switch` is appended when such a run continues a session (`-c`, `--continue`, `-r`, `--resume`) on 2.1.341 or later. Pure logic in `src/account_dialog.rs`, tests in `tests/launch_account_dialog.rs`. README notes the env var for `auto`/plain switching.

## [2026-12-10] port | list --usable-first

- Port of upstream claude-swap 9f2cfd9: `list --usable-first` orders usable accounts first, then those at a limit by when they free up (soonest first), then blocked with no known end, then unknown (error or stale reading). Blocked accounts with a known end show `· usable in ~40m` on the header; numbers stay the plain `list` numbers so `use <n>` / `delete <n>` still match. `list --json` rows carry `usable_at` (RFC 3339) with or without the flag. Pure judgement `usage::availability` / `usage::usable_first_order` in `src/usage/scoring.rs`; tests in `tests/list_usable_first.rs`.

## [2026-12-10] port | 7d stand-in from per-model weekly limits

- Port of upstream claude-swap 29f0950, display only: an account with no overall 7d window (Team and Enterprise seats) shows its most relevant per-model weekly window, preferring one whose reset has not passed, then the most used. `statusline` prints `<alias> 5h 39% · Fable 4%` from the cached reading; the TUI table's 7d cell shows `<name> NN%`, or `F 4%` when the name does not fit. Pure pick in `usage::weekly_stand_in`; scoring ignores model windows. Tests in `tests/weekly_stand_in.rs`.

## [2026-12-10] port | auto threshold and margin ranges

- Port of upstream claude-swap b2123c2 as a range check: `auto --threshold` accepts 40 to 99.9 and `--margin` 0 to 50; anything else is a usage error (exit 2) naming both bounds. Before, `--threshold 0` blocked every tick and a threshold above 100 kept `auto` on an exhausted account. Parsers in `src/cli.rs`; tests in `tests/auto_threshold_range.rs`.

## [2026-12-10] port | auto leaves a blind active account only for a verified one

- Port of upstream claude-swap 71fb686 / 0ff32d6 / ba9387d / 447e759 (issue #208). A 429 pauses an alias and its last good reading is served with its old time. The active account counts as blind when it is paused and its reading is older than `STALE_OK_SECS` (300 s), or when it has no reading at all. A frozen reading at or over the line (or `account_limited`) still switches at once. Below the line, `auto` waits (`active-usage-stale`) until the reading is `300 s + 2 × interval` old, or moves at once when there is no reading. It then switches only to a verified account (not paused, read this tick, eligible, `pressure <= threshold - margin`), with trigger `active-stale`. Otherwise it reports `no-verified-target`: exit 2, not blocked, no 600 s back-off. An alias left this way stays untrusted in the loop until it is read again; only the at-limit escape may land on it. Switch events carry `trigger` (`proactive` | `at-limit` | `active-stale`). Pure rule in `decide_blind` (`src/commands/auto.rs`); tests in `src/commands/auto_blind_tests.rs`.

## [2026-12-10] port | usage.request_log

- Port of upstream claude-swap c818f3f. With `[usage] request_log = true` in `config.toml` (off by default), every `fetch_usage` call logs one info line, success or failure: `usage request: <http-NNN|network> token <tag> pid <pid> (<exe>)`, then `request-id`, `x-request-id`, `cf-ray` when present and `retry-after` on a 429. The tag is a 12-hex hash, comparable only within one run. Header values are filtered to a safe character set and cut to 64; no token, email or body is logged. Code in `src/claude_api.rs`.

## [2026-12-10] port | an idle account's token is refreshed only after a 401

- Port of upstream claude-swap 8042fe0 (issue #596): a refresh token is spent once it is sent, so an inactive profile is first asked for usage with its stored access token, whatever its stored `expiresAt` says (the "refresh within 5 minutes of expiry" step is gone). A 200 returns at once and leaves `credentials.json` untouched; any failure other than 401 (429, 5xx, network) is returned with no token request. Only a 401 refreshes once, persists the rotation (other fields kept) and asks for usage once more. In `usage_and_token` (`src/claude_usage.rs`) the first request takes no lock; after its 401 the app lock is taken and, under it, a token another process has already rotated is tried once instead of refreshing, and a profile that has just become the live account is read with the live token and never refreshed. The active account is still never refreshed from here. Code in `src/claude_api.rs` (`stored_access_token`, `refresh_and_fetch`); tests in `tests/claude_refresh_after_401.rs`.

## [2026-12-10] port | tokens ledger

- Part A of upstream claude-swap `cswap tokens` (ff09e2b + 968186b): library module `claude_switch::tokens` reads Claude Code transcripts (`<config home>/projects/<project>/<session>.jsonl` and `<session>/subagents/*.jsonl`, last 8 days) incrementally by byte offset and counts per typed prompt the requests, tokens sent (input + cache read + cache write), received, peak context and models; requests are deduped by message id. No CLI command yet.
- Privacy: prompt text, reply text and transcript paths are never kept or printed. The cache `<app home>/cache/tokens-ledger.json` (versioned, written atomically) holds only numbers, FNV-1a path hashes, session/message/model ids and project basenames (`~` for the home dir). Code in `src/tokens/`; tests in `tests/tokens_ledger.rs`.

## [2026-12-10] port | tokens command and switch journal

- Part B of upstream claude-swap `cswap tokens` (ff09e2b + 968186b). `use` (`claude_store::switch_to`, after the commit) appends `{"ts":<ms>,"fromUuid","toUuid","toOrg"}` to `<app home>/switches.jsonl` (best effort; over 256 KiB it is rewritten without entries older than 8 days). `paper-claude-switch tokens [--hours N] [--limit N]` (hours clamped to 0.1..192) refreshes the ledger and credits each request, by its send time, to the saved profile whose `accountUuid` was live then (`organizationUuid` = `toOrg` preferred); no journal -> the live login's profile; unknown -> `?`. A request less than 60 s after a switch is counted as uncertain. Text and `--json` output; no network, no prompt or reply text. Code in `src/tokens/journal.rs`, `src/tokens/report.rs`, `src/commands/tokens.rs`; tests in `tests/tokens_journal.rs`, `tests/tokens_cmd.rs`.

## [2026-12-11] release | v0.7.0

- Port of claude-swap v1.4-v1.5: login ownership by the ids in `claudeAiOauth` (a relabelled config never sends one account's tokens to another), Claude Code's account dialog switched off for `launch` (and `-p --allow-account-switch` on 2.1.341+), `list --usable-first`, a weekly stand-in for the 7d column and status line, `auto` threshold/margin ranges and blind/stale handling after a 429, `[usage] request_log`, an idle account's token refreshed only after a 401, and the new `tokens` command with its switch journal `switches.jsonl`.
- `tests/claude_safety.rs`: two assertions follow the usage-first order (the stored token is asked once before any refresh); the safety rules they pin are unchanged.
- Not ported yet: `login --new` (scratch `claude auth login` sign-in).

## [2026-12-12] release | v0.7.1

- Per-profile renewal-date override (collab 20261210-181107-renewal-override).
- Windows: replacing `~/.claude/.credentials.json` (or any account file) is retried for ~2 s while another process, such as a running Claude Code or an antivirus scan, holds it open without delete sharing (`Access is denied (os error 5)`). `auth::persist_with_retry`, used by `atomic_write_private` and the account `WriteBatch` commit and rollback.
- `auto`: a failed switch is reported and retried at the next check instead of ending the loop; `--once` still returns the error.

## [2026-12-14] release | v0.7.2

- TUI: every usage gauge draws the same bar length; the used/left percentages after the bar are padded to three cells, so a gauge at 0% / 100% is no longer one cell shorter.

## [2026-12-16] release | v0.7.3

- TUI: the 5h Reset cell says `not started` when Claude reports a 5h window with no reset time (no message sent since the last window ended), instead of `--`, which read as missing data.

## [2026-12-16] release | v0.7.4

- TUI: when the 5h window has not opened, the 5h Reset cell shows `~` and the time it would reset if a message were sent now (now + 5h), instead of `not started`.

## [2026-12-22] update | identity 2.1.354; v0.7.5

- [[claude-api-identity]]: changelog checked through 2.1.354, no credential path, token format or usage/reset endpoint change. Notes for switching users: 2.1.347 starts asking in VS Code and background sessions too before a conversation continues on a different account (rolling out); 2.1.352 stops Claude Desktop overwriting the signed-in account in `~/.claude.json`; 2.1.354 recovers from a leftover `.oauth_refresh.lock` folder that has a file in it (the switcher still stops with "removing stale lock" on such a folder).

## [2026-12-28] update | identity 2.1.358; v0.7.6

- [[claude-api-identity]]: changelog checked through 2.1.358, no credential path, token format or usage/reset endpoint change.
- Measured from this machine's transcripts and `switches.jsonl` (2026-12-11 to 2026-12-28, 69 switches): the prompt cache does not follow a switch. The first request after a switch reused a median 12% of the previous context and wrote a median 167k tokens (379 requests); within one account the median reuse is 100% (140,026 requests). Caches are isolated per organization on Anthropic's side, so the switcher cannot carry one over; only fewer switches save it. README "Everyday use" explains it.

## [2026-12-28] release | v0.7.7

- Why: a switch makes open sessions write their context to the new account's cache (see v0.7.6). The switches close together on this machine were made by hand in the TUI (logs 2026-12-26 to 2026-12-28: 10 of 10), not by `auto`.
- TUI: `u` on another account asks first when the last switch in `switches.jsonl` is less than 15 minutes old, or when main sessions had a reply in the last hour (the prompt cache's lifetime). It names the sessions and the context they would send again. `src/tokens/open_sessions.rs` reads transcript tails (256 KiB, then 1 and 4 MiB) in the background every 60 s; the modification times come from the directory listing (0.3-0.5 s for 13,000 transcripts, against 2-4 s when each file is opened). The CLI `use` and `launch`, and launching from the TUI, do not ask.
- `auto`: `--cooldown` counts every switch in the journal, manual ones too, and applies to `--once` (event `cooldown`, exit 2). Before, only the loop's own switches counted and `--once` had no cooldown.
- Tests: `tests/auto_cooldown.rs`, `tests/open_sessions.rs`, `src/commands/auto_cooldown_tests.rs`, `src/tui/switch_confirm_tests.rs`.
