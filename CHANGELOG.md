# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] — 2026-07-25

First public release.

### Added

- `action-version` — verifies each `uses:` ref resolves to a real commit, so a
  typo'd or deleted version is caught before the push instead of ninety seconds
  into CI.
- `action-input` — validates `with:` keys against the action's **live**
  `action.yml`, with a "did you mean …?" suggestion for near-misses.
- `secret` — flags `secrets.*` references that aren't configured on the repo, as
  a warning (org and environment secrets are invisible to a repo-scoped listing).
- `action-pinned` (opt-in, `--require-pinned`) — reports actions referenced by a
  mutable tag rather than an immutable commit SHA.
- `--pin` — rewrites action refs to the SHA they currently resolve to, keeping
  the version as a trailing comment so Renovate and Dependabot keep working.
- `--json` for machine-readable output, `--offline` to skip all network checks.
- Findings report a precise `file:line`.
