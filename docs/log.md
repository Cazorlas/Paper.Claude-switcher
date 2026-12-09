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
