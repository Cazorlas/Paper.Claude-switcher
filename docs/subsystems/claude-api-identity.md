---
title: Claude API client and the Claude Code request identity
type: subsystem
created: 2026-12-01
updated: 2026-12-01
sources:
  - code: src/claude_api.rs
  - code: src/claude_usage.rs
  - code: README.md
  - ext: https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md
verified_at: dbe5798
---

# Claude API client and the Claude Code request identity

`src/claude_api.rs` is the one place the switcher talks to Anthropic: it reads usage,
claims weekly session resets, reads the account profile and refreshes OAuth tokens.

## What it calls

- **Usage**: `GET {api_base}/api/oauth/usage?at_wall=1&cedar_ember=1` with the profile's
  bearer token and `anthropic-beta: oauth-2025-04-20` (`src/claude_api.rs:251`).
  429 becomes `RateLimited` (honouring `retry-after`), 401 becomes `Unauthorized`.
- **Reset claim**: `claim_reset_grant` (`src/claude_api.rs:342`) validates the grant id,
  request id and organization UUID against the same limits Claude Code applies before
  sending anything.
- **Token refresh**: `refresh_oauth` (`src/claude_api.rs:529`) posts a `refresh_token`
  grant to `token_url` with Claude Code's OAuth client id.
- Default endpoints are in `Endpoints::default` (`src/claude_api.rs:218`); tests point
  them at a local server.

## The request identity

Usage and reset requests send `User-Agent: claude-cli/<version> (external, cli)` and
`x-app: cli` (`src/claude_api.rs:243`). Anthropic only tells Claude Code itself whether
this week's session reset was used; other clients get a reduced answer.

The version is `CLAUDE_CODE_VERSION` (`src/claude_api.rs:240`), overridable at run time
with `CS_CLAUDE_CODE_VERSION` (only `[A-Za-z0-9.-]` accepted, otherwise ignored).

### Matching a new Claude Code release

Done as a "chore: match Claude Code X; vY" commit, see [[release]]:

1. Read the changelog entries since the current identity. Look for changes to where
   credentials live (`~/.claude/.credentials.json`, `~/.claude.json`), the OAuth token
   format, or the usage/reset endpoints. A keyword search of the changelog through 2.1.333 found no such change.
2. Set `CLAUDE_CODE_VERSION` and its doc-comment example to the latest changelog version.
3. Update the version and "checked on" date in the README paragraph about the identity.
4. Bump the switcher version in all four places listed in [[release]].
5. `cargo test`, then a live `paper-claude-switch list` to confirm usage still loads.

> ⚠️ The version appears twice in `src/claude_api.rs` (the constant and the doc-comment
> example) and once in `README.md`. Update all three together; nothing tests that they agree.

> ⚠️ Do not add a check on the token prefix. The 2.1.332 changelog says
> `CLAUDE_CODE_OAUTH_TOKEN` on self-hosted runners may end its prefix in `oat02-` as well as `oat01-`; the client treats tokens as opaque strings and must keep doing so.

## Reset grants: full vs partial

`cedar_ember.grants` in the usage reply lists reset grants. Each names the windows it
`clears`. A full grant clears `five_hour` and `seven_day`; a partial one does not clear
`seven_day` (live 2026-12-01: `launch-2610-fable` clears only `five_hour` and
`seven_day_overage_included`). `ResetGrant::clears_weekly` (`src/claude_api.rs:71`) tells
them apart; an empty `clears` counts as full, for replies and caches from before the field.

The Resets column (`resets_label`, `src/claude_usage.rs:65`) counts only full grants and
shows partial ones after it as ` +N <kind>`, the kind being the word before " reset" in
the grant's label (`1 (12-11) +1 Fable`). The use-reset confirmation says
"does not clear the 7d limit" for a partial grant.

> ⚠️ Never add partial grants to the main reset count. An account at 100% 7d with only
> a Fable grant would look as if a reset could unblock it; using one leaves 7d where it is.

> ⚠️ Which grant a claim uses is the server's `next_grant_id`, not ours. It named the
> Fable grant on 2026-12-01 for an account whose full grant was listed but used up.

## Refresh ownership

> ⚠️ For the **active** profile, never refresh: Claude Code owns that refresh lineage, and
> rotating it from here signs Claude Code out. `usage_and_token_for_profile` returns
> `TokenExpired` instead (`src/claude_api.rs:633`).

> ⚠️ For inactive profiles, the rotated credentials are written to the profile's credentials file
> **before** the usage request is sent (`src/claude_api.rs:666`).
> A refresh token is single-use; if the usage call failed first and the new token was
> never saved, the profile would be dead.

A profile shown as "sign-in expired" means the refresh came back `Dead` (refresh token
rejected). That is account state, not a client bug: log in again with `claude` → `/login`,
then `paper-claude-switch login`.
