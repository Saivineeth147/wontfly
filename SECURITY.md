# Security Policy

## Reporting a vulnerability

Please report security issues privately via
[GitHub Security Advisories](https://github.com/Saivineeth147/preflight/security/advisories/new)
rather than a public issue. I aim to acknowledge within 72 hours.

## What preflight does with your credentials and code

Worth stating plainly, because this tool reads a token and talks to an API:

- **Your token is read, never stored or logged.** It comes from `GITHUB_TOKEN`,
  `GH_TOKEN`, or `gh auth token`, is used as a bearer token against
  `api.github.com`, and is never written to disk or included in any output.
- **Secret *values* are never requested.** The secret check calls
  `GET /repos/{o}/{r}/actions/secrets`, which returns only secret *names* by
  design. There is no code path that can retrieve a secret's value.
- **Only GitHub is contacted.** The single host is `api.github.com` (overridable
  via `PREFLIGHT_API_BASE`, which exists so tests can point at a local mock).
- **Requests are read-only.** Every call is a `GET`. `preflight` never mutates
  anything on GitHub.
- **`--pin` writes to your workflow files only.** It rewrites `uses:` lines in
  the files you pointed it at, and nothing else. Run it on a clean working tree
  so the diff is easy to review.
- **No telemetry.** Nothing is collected or sent anywhere.

## Supply chain

The dependency tree is deliberately small and audited in CI by `cargo-deny`
(advisories, licenses, and duplicate/banned crates) on every push. TLS is
`rustls`, so there is no OpenSSL linkage.
