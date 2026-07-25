# preflight — Design & Engineering Standards

Internal engineering doc. The bar is "what a serious org ships when it open-sources a
tool": a pure, testable core; I/O isolated behind mockable traits; every failure mode
enumerated and handled; no test touches the network; a hard pre-release gate.

## 1. What it does

Catch the CI-config errors that would fail your push **before** you push — specifically
the *live-state* class that a static linter structurally cannot see:

- an action version that doesn't exist (`actions/checkout@v99`),
- a secret referenced but not configured,
- an input the *real* (live `action.yml`) action doesn't accept.

It **wraps** `actionlint` for the static layer (never reinvents it) and extends to
GitLab/CircleCI, where no local checker exists.

## 2. Architecture — pure core, I/O at the edges

| crate | responsibility | how it's tested |
|-------|----------------|-----------------|
| `preflight-core` | domain: workflow parser, models, `Finding`/`Severity`, check traits. **No I/O.** | unit + snapshot |
| `preflight-github` | live-state provider (GitHub API) behind a `StateProvider` trait | `wiremock` (no network) |
| `preflight-checks` | checks = core model + `StateProvider` → findings | fake provider (no network) |
| `preflight-actionlint` | detect/invoke bundled `actionlint`, parse & merge its findings | recorded-output fixtures |
| `preflight-cli` | the `preflight` binary: clap, config, rendering (human + `--json`), exit codes | `assert_cmd` + `insta` |

Rule: the model and check logic never perform I/O; every network call sits behind a trait
so the entire suite runs offline, tokenless, deterministically.

## 3. Failure catalog (what we harden against)

**Parsing** — malformed YAML → typed error with location, never a panic; empty / non-workflow
file → clear skip; flow style, anchors/aliases, block scalars, comments (a `#  uses:` in a
comment must NOT be treated as a step); dynamic `${{ }}` refs; matrix-templated refs; local
`./` and `docker://`; reusable workflows; nested action paths (`owner/repo/sub@ref`).

**Network / API** — offline → degrade to static-only + warn; no token → GitHub 60/hr limit,
detect and warn with an auth hint; 401/403; rate-limited (read the reset header, degrade
gracefully); 404 vs private repo; timeouts / 5xx → retry with backoff, then degrade; the
auto-provided `GITHUB_TOKEN` is never flagged.

**False-positive guards (the trust killers)** — dynamic refs are never flagged; a missing
secret is a **WARNING**, not an error, unless we've confirmed it's absent from repo *and*
org *and* environment scopes (org/env secrets are invisible to the repo API); if we can't
list secrets at all (perm/403) we **skip** that check, never guess; branch/tag/SHA refs are
all resolved; reusable-workflow vs action is distinguished (no input-check on workflows);
composite/docker actions without a root `action.yml` skip input validation.

**Security** — secret *values* are never fetched, printed, or logged (we check names only);
tokens come from env / `gh` and are never persisted or logged; no workflow is ever executed;
supply chain is minimal, pinned, and `cargo-deny`-audited.

**Operational** — exit `0` clean / `1` findings / `2` tool-error (for CI gating);
deterministic output; `--json` for machines; `--offline`; API results cached to stay fast
and under rate limits.

## 4. Testing standard (non-negotiable)

- **No test touches the network.** Network code is exercised via `wiremock`; check logic via
  fake providers. CI runs with zero secrets.
- Layers: unit (parser shapes, ref parsing), integration (checks vs a fake provider covering
  *every* failure mode above), snapshot (`insta`) for rendered output, CLI (`assert_cmd`).
- `proptest` on the parser: arbitrary input must never panic.
- CI matrix: macOS + Linux + Windows; `clippy -D warnings`; `rustfmt --check`; `cargo-deny`.

## 5. Pre-release gate (must all pass before public)

1. Green on all three OSes; clippy/-D, fmt, and deny clean.
2. Dogfooded on real repos and the edge-case corpus; zero false positives observed.
3. Docs complete: README (+ demo GIF), SECURITY.md, CONTRIBUTING.md, CODE_OF_CONDUCT.md,
   LICENSE, CHANGELOG.md.
4. Reproducible release binaries for macOS/Linux/Windows built in CI.
5. Secret-leak audit of all output paths.
6. SemVer `0.1.0`, tagged, notes written.
