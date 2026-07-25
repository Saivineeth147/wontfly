# Contributing

Thanks for considering it. Issues and PRs are both welcome.

## The one rule for new checks

**Every new check must state how it avoids false positives.**

A checker that cries wolf gets turned off, and a checker that's turned off
protects nobody. So a new check needs an answer to: *what happens when we can't
determine the truth?* The existing answers are the model:

- Can't reach GitHub / rate-limited / no access → stay silent.
- Can't prove absence (org and environment secrets are invisible to a
  repo-scoped listing) → warning, not error.
- Value is dynamic (`@${{ matrix.v }}`) or non-checkable (`./local`,
  `docker://`) → don't guess.

Errors are reserved for things that will *definitely* fail the run.

## Development

```bash
cargo test --workspace --all-targets   # no test touches the network
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

Tests must stay offline: the check engine runs against an in-memory
`StateProvider`, and HTTP behaviour is tested against a `wiremock` server. If you
add a network call, add its failure modes (403, 5xx, timeout, malformed body) to
the mock tests too — those paths decide whether we stay quiet or cry wolf.

## Architecture

- `preflight-core` — pure. Parsing, the check engine, SHA rewriting. No I/O.
- `preflight-github` — every network call, behind the `StateProvider` trait.
- `preflight-cli` — argument parsing, discovery, rendering.

Keeping I/O behind one seam is what makes the engine testable without a token.
Please don't introduce network calls into `preflight-core`.

## Commits and PRs

Small and focused beats large and sweeping. Explain *why* in the description —
the what is visible in the diff. CI must be green (tests on Linux/macOS/Windows,
clippy, rustfmt, cargo-deny).
