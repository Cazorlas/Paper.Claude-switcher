# paper-claude-switch -- documentation

Claude Code multi-account switcher (Rust CLI + TUI) with a usage dashboard and automatic switching before the usage limit.

This directory is a wiki maintained by an LLM: linked markdown pages, nothing outside the
repository. The rules are in [`CLAUDE.md`](CLAUDE.md).

## Start here

This wiki grows as work touches new areas.

- Changing how the switcher talks to Anthropic, or matching a new Claude Code release: [[claude-api-identity]] -> [[release]]

---

## concepts

_(none yet)_

## architecture

_(none yet)_

## subsystems

- [[claude-api-identity]] -- usage, reset and refresh requests; the Claude Code User-Agent identity

## decisions

_(none yet)_

## reference

_(none yet)_

## operations

- [[release]] -- version bump, tag, release workflow

## history

_(none yet)_

---

## Using this wiki

```
/docs-sync     right after a deploy or release -- reads only what changed since verified_at
/docs-lint     integrity check (orphans, broken links, broken sources, stale, unverified)
/docs-query    ask the docs. If it is not there, the answer says so
/docs-status   commits not yet reflected, stale pages, recent work
```

Every page carries `verified_at`, the commit it was checked against. Change code, run
`/docs-sync`.
