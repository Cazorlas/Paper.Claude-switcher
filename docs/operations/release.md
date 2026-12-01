---
title: Releasing a version
type: operation
created: 2026-12-01
updated: 2026-12-01
sources:
  - code: .github/workflows/release.yml
  - code: Cargo.toml
  - code: VERSION
  - code: npm/package.json
verified_at: 327298d
---

# Releasing a version

| Step | Where |
|---|---|
| Bump the version | `Cargo.toml`, `VERSION`, `npm/package.json`; `Cargo.lock` follows on the next build |
| Test | `cargo test --locked` (on this Windows machine: `cargo +stable-x86_64-pc-windows-gnu test`) |
| Commit | `chore: <what>; vX.Y.Z` on `main` |
| Tag and push | `git tag vX.Y.Z && git push origin main vX.Y.Z` |

Pushing a `v*` tag runs `.github/workflows/release.yml`, which builds Windows, macOS
(x64, arm64) and Linux binaries.

> ⚠️ Dependabot merges dependency bumps straight to `main`, so a push is often rejected.
> Fetch and rebase onto `origin/main`, rerun `cargo test --locked`, and tag only after
> the rebase: a tag made before it points at a commit that never reaches `main`.

See [[claude-api-identity]] for the most common release, matching a new Claude Code version.
