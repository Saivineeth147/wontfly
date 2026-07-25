//! The reality-check engine: given a [`ParsedWorkflow`] and a [`StateProvider`]
//! (the single I/O seam), produce [`Finding`]s.
//!
//! This is where the false-positive guards from `DESIGN.md` live — the logic that
//! decides Error vs Warning vs stay-silent. Nothing here performs I/O; the real
//! GitHub-backed provider lives in its own crate, and tests use an in-memory fake,
//! so the entire engine is exercised offline and tokenless.

use std::collections::BTreeSet;

use crate::ActionRef;
use crate::workflow::{Location, ParsedWorkflow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// A guaranteed failure — the push will not survive CI.
    Error,
    /// Probably wrong, but we can't be certain (see the secret guard).
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    /// Stable machine key for the check that produced this (for `--json`, docs, suppression).
    pub check: &'static str,
    pub location: Option<Location>,
    pub message: String,
    /// 1-based source line, when known — what editors and CI annotations need.
    pub line: Option<u32>,
}

/// Which checks to run. Everything here is on by default except `require_pinned`,
/// which is opt-in: most repos legitimately use `@v4`, so flagging every mutable
/// tag by default would be noise, not signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    /// Report actions referenced by a mutable tag/branch instead of a commit SHA.
    pub require_pinned: bool,
}

/// Whether an action ref resolves to a real commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefStatus {
    Exists,
    Missing,
    /// Couldn't determine — offline, rate-limited, or private without access. We
    /// must NOT flag these: silence beats a false positive.
    Unknown,
}

/// What secrets we were able to enumerate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretVisibility {
    /// The secret names visible to us (repo plus any org/env scopes we could read).
    Known(BTreeSet<String>),
    /// We couldn't list secrets at all (no permission / offline). Skip the check —
    /// never guess.
    Unavailable,
}

/// The one I/O seam. The real implementation talks to the GitHub API (its own
/// crate); tests use an in-memory fake. Nothing else in the engine does I/O.
pub trait StateProvider {
    fn action_ref_exists(&self, action: &ActionRef) -> RefStatus;
    /// Inputs the live `action.yml` declares, or `None` when unknown (couldn't
    /// fetch, or a composite/docker action declaring none) — in which case input
    /// validation is skipped rather than guessed.
    fn action_inputs(&self, action: &ActionRef) -> Option<BTreeSet<String>>;
    fn configured_secrets(&self) -> SecretVisibility;
}

fn finding(
    severity: Severity,
    check: &'static str,
    location: Option<Location>,
    message: String,
    line: Option<u32>,
) -> Finding {
    Finding {
        severity,
        check,
        location,
        message,
        line,
    }
}

/// Levenshtein distance, used only to suggest the input the author likely meant.
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let sub = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + sub);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The declared input closest to `key`, when it's near enough to be a plausible
/// typo (a third of the length, so `node-versionx` -> `node-version` but two
/// genuinely different names never get paired).
fn suggest<'a>(key: &str, inputs: &'a BTreeSet<String>) -> Option<&'a str> {
    let budget = (key.len() / 3).max(1);
    inputs
        .iter()
        .map(|c| (edit_distance(key, c), c))
        .filter(|(d, _)| *d <= budget)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c.as_str())
}

/// Run the reality checks over a parsed workflow with default options.
pub fn check_workflow(wf: &ParsedWorkflow, provider: &dyn StateProvider) -> Vec<Finding> {
    check_workflow_with(wf, provider, Options::default())
}

/// Run the reality checks over a parsed workflow.
pub fn check_workflow_with(
    wf: &ParsedWorkflow,
    provider: &dyn StateProvider,
    options: Options,
) -> Vec<Finding> {
    let mut findings = Vec::new();

    for u in &wf.uses {
        let Some(action) = &u.action else { continue };
        match provider.action_ref_exists(action) {
            RefStatus::Missing => findings.push(finding(
                Severity::Error,
                "action-version",
                Some(u.location.clone()),
                format!(
                    "`{}` — version `{}` does not exist (the run fails immediately)",
                    u.raw, action.git_ref
                ),
                u.line,
            )),
            // Never a false positive on a ref we couldn't verify.
            RefStatus::Unknown => {}
            RefStatus::Exists => {
                // Input validation: not for reusable workflows, and only when we
                // actually know the action's declared inputs.
                if !u.reusable_workflow
                    && !u.with_keys.is_empty()
                    && let Some(inputs) = provider.action_inputs(action)
                {
                    for key in &u.with_keys {
                        if !inputs.contains(key) {
                            let hint = match suggest(key, &inputs) {
                                Some(c) => format!(" — did you mean `{c}`?"),
                                None => String::new(),
                            };
                            findings.push(finding(
                                Severity::Error,
                                "action-input",
                                Some(u.location.clone()),
                                format!(
                                    "`{}` — input `{}` is not accepted by this action{hint}",
                                    u.raw, key
                                ),
                                u.line,
                            ));
                        }
                    }
                }

                // Supply-chain: a tag or branch can be repointed at new code by
                // anyone with write access to the action's repo. Opt-in, because
                // most repos legitimately track `@v4`.
                if options.require_pinned && !u.reusable_workflow && !u.is_pinned() {
                    findings.push(finding(
                        Severity::Warning,
                        "action-pinned",
                        Some(u.location.clone()),
                        format!(
                            "`{}` is not pinned to a commit SHA — tags are mutable, so this \
                             action's code can change under you (run `preflight --pin` to fix)",
                            u.raw
                        ),
                        u.line,
                    ));
                }
            }
        }
    }

    // Secret configuration. A missing secret is a WARNING, never an error: it may
    // be an org or environment secret the repo-scope API can't see. If we can't
    // list secrets at all, we stay silent rather than guess.
    if let SecretVisibility::Known(configured) = provider.configured_secrets() {
        for name in &wf.secret_refs {
            // Auto-provided token; never "configured" by the user.
            if name == "GITHUB_TOKEN" {
                continue;
            }
            if !configured.contains(name) {
                findings.push(finding(
                    Severity::Warning,
                    "secret",
                    None,
                    format!("`secrets.{name}` is not a configured repo secret — if it's an org or environment secret, you can ignore this"),
                    wf.secret_lines.get(name).copied(),
                ));
            }
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::parse;
    use pretty_assertions::assert_eq;

    /// An in-memory provider so the engine is tested with zero network / token.
    struct Fake {
        missing_refs: BTreeSet<String>,
        unknown_refs: BTreeSet<String>,
        inputs: Option<BTreeSet<String>>,
        secrets: SecretVisibility,
    }
    impl Default for Fake {
        fn default() -> Self {
            Fake {
                missing_refs: BTreeSet::new(),
                unknown_refs: BTreeSet::new(),
                inputs: None,
                secrets: SecretVisibility::Known(BTreeSet::new()),
            }
        }
    }
    fn refkey(a: &ActionRef) -> String {
        format!("{}/{}@{}", a.owner, a.repo, a.git_ref)
    }
    impl StateProvider for Fake {
        fn action_ref_exists(&self, a: &ActionRef) -> RefStatus {
            if self.missing_refs.contains(&refkey(a)) {
                RefStatus::Missing
            } else if self.unknown_refs.contains(&refkey(a)) {
                RefStatus::Unknown
            } else {
                RefStatus::Exists
            }
        }
        fn action_inputs(&self, _a: &ActionRef) -> Option<BTreeSet<String>> {
            self.inputs.clone()
        }
        fn configured_secrets(&self) -> SecretVisibility {
            self.secrets.clone()
        }
    }
    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }
    fn run(src: &str, p: &dyn StateProvider) -> Vec<Finding> {
        check_workflow(&parse(src).unwrap(), p)
    }

    const CHECKOUT_V99: &str =
        "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v99\n";
    const DEPLOY_SECRET: &str =
        "jobs:\n  b:\n    runs-on: x\n    steps:\n      - run: deploy ${{ secrets.DEPLOY_KEY }}\n";

    #[test]
    fn missing_version_is_an_error() {
        let f = Fake {
            missing_refs: set(&["actions/checkout@v99"]),
            ..Default::default()
        };
        let out = run(CHECKOUT_V99, &f);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].severity, Severity::Error);
        assert_eq!(out[0].check, "action-version");
    }

    #[test]
    fn unknown_ref_is_silent_not_a_false_positive() {
        let f = Fake {
            unknown_refs: set(&["actions/checkout@v99"]),
            ..Default::default()
        };
        assert!(run(CHECKOUT_V99, &f).is_empty());
    }

    #[test]
    fn bad_input_on_existing_action_is_an_error() {
        let src = "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: a/b@v1\n        with:\n          nope: 1\n";
        let f = Fake {
            inputs: Some(set(&["node-version"])),
            ..Default::default()
        };
        let out = run(src, &f);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].check, "action-input");
    }

    #[test]
    fn reusable_workflow_inputs_are_not_validated() {
        // A reusable workflow's `with:` are workflow inputs, not action inputs.
        let src = "jobs:\n  c:\n    uses: o/r/.github/workflows/ci.yml@v1\n    with:\n      anything: 1\n";
        let f = Fake {
            inputs: Some(set(&["only-this"])),
            ..Default::default()
        };
        assert!(run(src, &f).is_empty());
    }

    #[test]
    fn unknown_inputs_skip_the_check() {
        let src = "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: a/b@v1\n        with:\n          nope: 1\n";
        let f = Fake {
            inputs: None,
            ..Default::default()
        }; // couldn't fetch action.yml
        assert!(run(src, &f).is_empty());
    }

    #[test]
    fn missing_secret_is_a_warning_not_an_error() {
        let f = Fake {
            secrets: SecretVisibility::Known(set(&[])),
            ..Default::default()
        };
        let out = run(DEPLOY_SECRET, &f);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].severity, Severity::Warning);
        assert_eq!(out[0].check, "secret");
    }

    #[test]
    fn configured_secret_passes() {
        let f = Fake {
            secrets: SecretVisibility::Known(set(&["DEPLOY_KEY"])),
            ..Default::default()
        };
        assert!(run(DEPLOY_SECRET, &f).is_empty());
    }

    #[test]
    fn github_token_is_never_flagged() {
        let src = "jobs:\n  b:\n    runs-on: x\n    steps:\n      - run: gh api ${{ secrets.GITHUB_TOKEN }}\n";
        let f = Fake {
            secrets: SecretVisibility::Known(set(&[])),
            ..Default::default()
        };
        assert!(run(src, &f).is_empty());
    }

    #[test]
    fn a_typo_gets_a_did_you_mean_suggestion() {
        let src = "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: a/b@v1\n        with:\n          node-versionx: 20\n";
        let f = Fake {
            inputs: Some(set(&["node-version", "cache"])),
            ..Default::default()
        };
        let out = run(src, &f);
        assert_eq!(out.len(), 1);
        assert!(
            out[0].message.contains("did you mean `node-version`?"),
            "got {}",
            out[0].message
        );
    }

    #[test]
    fn an_unrelated_input_gets_no_bogus_suggestion() {
        let src = "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: a/b@v1\n        with:\n          totally-different: 1\n";
        let f = Fake {
            inputs: Some(set(&["node-version"])),
            ..Default::default()
        };
        let out = run(src, &f);
        assert_eq!(out.len(), 1);
        assert!(
            !out[0].message.contains("did you mean"),
            "got {}",
            out[0].message
        );
    }

    #[test]
    fn findings_carry_source_lines() {
        let f = Fake {
            missing_refs: set(&["actions/checkout@v99"]),
            ..Default::default()
        };
        assert_eq!(run(CHECKOUT_V99, &f)[0].line, Some(5));

        let f2 = Fake {
            secrets: SecretVisibility::Known(set(&[])),
            ..Default::default()
        };
        assert_eq!(run(DEPLOY_SECRET, &f2)[0].line, Some(5));
    }

    fn run_with(src: &str, p: &dyn StateProvider, o: Options) -> Vec<Finding> {
        check_workflow_with(&parse(src).unwrap(), p, o)
    }

    #[test]
    fn unpinned_action_is_flagged_only_when_requested() {
        let src = "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v4\n";
        let f = Fake::default();
        // Default: silent — most repos legitimately track a major tag.
        assert!(run(src, &f).is_empty());

        let out = run_with(
            src,
            &f,
            Options {
                require_pinned: true,
            },
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].check, "action-pinned");
        assert_eq!(out[0].severity, Severity::Warning);
    }

    #[test]
    fn a_sha_pinned_action_is_never_flagged() {
        let sha = "b".repeat(40);
        let src = format!(
            "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@{sha}\n"
        );
        assert!(
            run_with(
                &src,
                &Fake::default(),
                Options {
                    require_pinned: true
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn unavailable_secrets_skip_the_check() {
        let f = Fake {
            secrets: SecretVisibility::Unavailable,
            ..Default::default()
        };
        assert!(
            run(DEPLOY_SECRET, &f).is_empty(),
            "if we can't list secrets we must not guess"
        );
    }
}
