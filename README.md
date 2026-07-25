# preflight

**Catch the CI failures a linter can't see — before you push.**

[![CI](https://github.com/Saivineeth147/preflight/actions/workflows/ci.yml/badge.svg)](https://github.com/Saivineeth147/preflight/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.97%2B-orange.svg)](https://www.rust-lang.org)

You push. You wait ninety seconds. CI dies on line 7:

```
Error: Unable to resolve action `actions/checkout@v99`, unable to find version `v99`
```

The YAML was perfectly valid. Every static linter passed it. The version just
doesn't exist — and nothing on your machine knew that, because knowing it
requires asking GitHub.

`preflight` asks.

```console
$ preflight
.github/workflows/ci.yml:7 ✗ `actions/checkout@v99` — version `v99` does not exist (the run fails immediately) [build:0]
.github/workflows/ci.yml:8 ✗ `actions/setup-node@v4` — input `node-versionx` is not accepted by this action — did you mean `node-version`? [build:1]
.github/workflows/ci.yml:11 ⚠ `secrets.DEPLOY_KEY` is not a configured repo secret — if it's an org or environment secret, you can ignore this

2 error(s), 1 warning(s)
```

Three seconds, on your machine, before the push.

## Why this exists

Static linters — [actionlint](https://github.com/rhysd/actionlint) chief among
them, and it's excellent — check whether your workflow is *well-formed*. They
cannot check whether it is *true*, because truth lives on the server:

| Question | Static linter | preflight |
|---|---|---|
| Is the YAML valid? Is `runs-on` a real label? | ✅ | — use actionlint |
| Does `actions/checkout@v99` **exist**? | ❌ can't know | ✅ |
| Does this action **accept** `node-versionx`? | ⚠️ only for actions in its bundled list | ✅ reads the live `action.yml` |
| Is `secrets.DEPLOY_KEY` **configured** on this repo? | ❌ can't know | ✅ |
| Is this action **pinned** to an immutable SHA? | ❌ | ✅ and `--pin` fixes it |

They're complementary. Run actionlint for structure, `preflight` for reality.

## Install

```bash
cargo install preflight-ci      # binary is called `preflight`
```

Or grab a binary from [Releases](https://github.com/Saivineeth147/preflight/releases).

`preflight` uses `GITHUB_TOKEN`/`GH_TOKEN` if set, otherwise falls back to
`gh auth token`. Without a token it still works on public actions, just against
GitHub's 60-requests/hour unauthenticated limit.

## Use

```bash
preflight                            # check .github/workflows
preflight path/to/workflow.yml       # check specific files
preflight --json                     # machine-readable, for CI
preflight --offline                  # parse/validate only, no network
```

Exit codes: `0` clean · `1` at least one error · `2` the tool itself failed.
Warnings never fail your build.

### Pin your actions to SHAs

A git tag is mutable. Anyone with write access to an action's repo can repoint
`@v4` at new code — which is exactly how the
[tj-actions/changed-files compromise](https://unit42.paloaltonetworks.com/github-actions-supply-chain-attack/)
reached ~23,000 repositories in March 2025 and dumped their CI secrets. Pinning
to a full commit SHA is the single highest-impact control against it.

```console
$ preflight --pin
pinned 2 action(s) in .github/workflows/ci.yml
```

```diff
-      - uses: actions/checkout@v4
+      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
```

The version stays as a trailing comment, so Renovate and Dependabot keep
updating it. To report unpinned actions without rewriting anything, use
`--require-pinned`.

## How it avoids crying wolf

A checker you don't trust is a checker you turn off. The rules:

- **A missing secret is a warning, never an error.** Repo-scoped listing can't
  see org or environment secrets, so we can't prove absence.
- **If we can't reach GitHub, we say nothing.** Offline, rate-limited, or a
  private repo you lack access to → the check is skipped, not failed.
- **Unverifiable refs are silent.** `@${{ matrix.version }}`, `./local-action`,
  and `docker://` images are never guessed at.
- **Reusable workflow inputs aren't validated as action inputs.** They're a
  different thing with different rules.
- **Comments are invisible**, because we parse YAML rather than grepping text.
- **Unpinned actions are opt-in.** Most repos legitimately track `@v4`.

## What it checks

| check | severity | what it means |
|---|---|---|
| `action-version` | error | The ref doesn't resolve to a commit — the run dies immediately. |
| `action-input` | error | The live `action.yml` doesn't declare this input. Suggests the nearest match. |
| `secret` | warning | Not a configured repo secret (may be org/environment scoped). |
| `action-pinned` | warning | Mutable tag instead of a commit SHA. Opt-in via `--require-pinned`. |

## In CI

```yaml
- uses: actions/checkout@v4
- run: cargo install preflight-ci
- run: preflight --json
  env:
    GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
```

## Design

Three crates: `preflight-core` is pure (parsing, checks, SHA rewriting) with
zero I/O; `preflight-github` holds every network call behind one trait;
`preflight-cli` composes them. Because I/O sits behind that single seam, the
entire check engine is tested offline with no token — and network behaviour is
tested against a mock server, including the failure modes (403, 5xx, timeouts,
malformed responses) that decide whether we stay quiet or cry wolf.

See [docs/DESIGN.md](./docs/DESIGN.md) for the full failure catalog.

## Contributing

Issues and PRs welcome — see [CONTRIBUTING.md](./CONTRIBUTING.md). The bar is:
every new check must state how it avoids false positives.

## License

MIT — see [LICENSE](./LICENSE).
