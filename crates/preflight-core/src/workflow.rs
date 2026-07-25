//! Parse a CI workflow and extract the constructs we validate against reality:
//! action `uses:` references (with their `with:` input keys) and `secrets.*`
//! references.
//!
//! We parse with a real YAML parser and walk the resulting tree — never regex on
//! raw source — so flow style, anchors/aliases, block scalars, and comments are
//! all handled correctly. A `# uses: evil/action@v1` in a comment is invisible to
//! us, exactly as it is to GitHub.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;
use serde_yaml_ng::Value;

use crate::ActionRef;

/// Where a finding lives, for reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub job: String,
    /// `None` for a job-level `uses:` (a reusable-workflow call).
    pub step: Option<usize>,
}

/// A single `uses:` occurrence, pre-classified so downstream checks never
/// false-positive on things that can't be verified statically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionUse {
    /// The raw `uses:` value, verbatim.
    pub raw: String,
    /// Parsed `owner/repo@ref`, or `None` when the ref is dynamic (`${{ }}`),
    /// local (`./`), a docker image (`docker://`), or otherwise unparseable.
    pub action: Option<ActionRef>,
    /// A reusable workflow call (`owner/repo/.github/workflows/x.yml@ref`): its
    /// ref existence is checkable, but it must NOT be input-validated like an action.
    pub reusable_workflow: bool,
    /// The ref embeds an expression (`@${{ matrix.v }}`) — not statically checkable.
    pub dynamic: bool,
    /// Keys under the step's `with:` mapping.
    pub with_keys: Vec<String>,
    pub location: Location,
    /// 1-based source line of this `uses:`, when we could locate it.
    pub line: Option<u32>,
}

impl ActionUse {
    /// True when the ref is a full 40-character commit SHA — the only immutable
    /// way to reference an action. Tags and branches can be repointed at new code
    /// by anyone with write access to the action's repo (this is exactly how the
    /// tj-actions/changed-files compromise reached ~23,000 repositories).
    pub fn is_pinned(&self) -> bool {
        self.action
            .as_ref()
            .is_some_and(|a| is_commit_sha(&a.git_ref))
    }
}

/// A full-length commit SHA: 40 lowercase hex characters.
pub fn is_commit_sha(git_ref: &str) -> bool {
    git_ref.len() == 40 && git_ref.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Everything a reality check needs, extracted from one workflow file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWorkflow {
    pub uses: Vec<ActionUse>,
    /// Distinct secret names referenced anywhere in the file (`${{ secrets.NAME }}`).
    pub secret_refs: BTreeSet<String>,
    /// First 1-based source line each secret is referenced on.
    pub secret_lines: BTreeMap<String, u32>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("invalid YAML: {0}")]
    Yaml(String),
    #[error("not a workflow file (no `jobs:` mapping)")]
    NotAWorkflow,
}

fn secret_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"secrets\.([A-Za-z0-9_]+)").expect("valid regex"))
}

/// Parse a GitHub Actions workflow's source into the constructs we check.
pub fn parse(source: &str) -> Result<ParsedWorkflow, ParseError> {
    let doc: Value =
        serde_yaml_ng::from_str(source).map_err(|e| ParseError::Yaml(e.to_string()))?;
    let root = doc.as_mapping().ok_or(ParseError::NotAWorkflow)?;
    let jobs = root
        .get("jobs")
        .and_then(Value::as_mapping)
        .ok_or(ParseError::NotAWorkflow)?;

    let mut uses = Vec::new();
    for (job_key, job_val) in jobs {
        let job_id = job_key.as_str().unwrap_or("<job>").to_string();
        let Some(job) = job_val.as_mapping() else {
            continue;
        };

        // A job-level `uses:` is a reusable-workflow call.
        if let Some(u) = job.get("uses").and_then(Value::as_str) {
            let with_keys = with_keys(job.get("with"));
            uses.push(classify(
                u,
                with_keys,
                Location {
                    job: job_id.clone(),
                    step: None,
                },
            ));
        }

        // Step-level `uses:`.
        if let Some(steps) = job.get("steps").and_then(Value::as_sequence) {
            for (i, step) in steps.iter().enumerate() {
                let Some(step_map) = step.as_mapping() else {
                    continue;
                };
                if let Some(u) = step_map.get("uses").and_then(Value::as_str) {
                    let with_keys = with_keys(step_map.get("with"));
                    uses.push(classify(
                        u,
                        with_keys,
                        Location {
                            job: job_id.clone(),
                            step: Some(i),
                        },
                    ));
                }
            }
        }
    }

    let mut secret_refs = BTreeSet::new();
    collect_secrets(&doc, &mut secret_refs);

    resolve_uses_lines(source, &mut uses);
    let secret_lines = resolve_secret_lines(source, &secret_refs);

    Ok(ParsedWorkflow {
        uses,
        secret_refs,
        secret_lines,
    })
}

/// Attach 1-based source lines to each `uses:`.
///
/// `serde_yaml_ng`'s `Value` doesn't carry spans, so we locate each occurrence in
/// the raw text instead of reimplementing a span-preserving parser: the k-th use of
/// a given `uses:` value maps to the k-th line declaring that value. That is
/// order-independent and exact for duplicates; anything we can't locate stays
/// `None` and simply reports without a line rather than guessing a wrong one.
fn resolve_uses_lines(source: &str, uses: &mut [ActionUse]) {
    let mut lines_by_value: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for (i, line) in source.lines().enumerate() {
        if let Some(value) = uses_value_on_line(line) {
            lines_by_value.entry(value).or_default().push(i as u32 + 1);
        }
    }
    let mut consumed: BTreeMap<&str, usize> = BTreeMap::new();
    for u in uses.iter_mut() {
        let nth = consumed.entry(u.raw.as_str()).or_insert(0);
        u.line = lines_by_value
            .get(u.raw.as_str())
            .and_then(|ls| ls.get(*nth))
            .copied();
        *nth += 1;
    }
}

/// The value of a `uses:` key on this line, if it is one.
fn uses_value_on_line(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let t = t.strip_prefix("- ").map_or(t, str::trim_start);
    let rest = t.strip_prefix("uses:")?;
    let mut v = rest.trim();
    // Drop a trailing comment (` # pinned to v4`), then surrounding quotes.
    if let Some(hash) = v.find(" #") {
        v = v[..hash].trim_end();
    }
    Some(v.trim_matches(['"', '\'']))
}

/// First line each secret name appears on, for reporting.
fn resolve_secret_lines(source: &str, names: &BTreeSet<String>) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for (i, line) in source.lines().enumerate() {
        for cap in secret_regex().captures_iter(line) {
            let name = &cap[1];
            if names.contains(name) {
                out.entry(name.to_string()).or_insert(i as u32 + 1);
            }
        }
    }
    out
}

fn with_keys(with: Option<&Value>) -> Vec<String> {
    with.and_then(Value::as_mapping)
        .map(|m| {
            m.iter()
                .filter_map(|(k, _)| k.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn classify(raw: &str, with_keys: Vec<String>, location: Location) -> ActionUse {
    let dynamic = raw.contains("${{");
    let local = raw.starts_with("./");
    let docker = raw.starts_with("docker://");
    let reusable_workflow = raw.contains("/.github/workflows/");
    let action = if dynamic || local || docker {
        None
    } else {
        ActionRef::parse(raw)
    };
    ActionUse {
        raw: raw.to_string(),
        action,
        reusable_workflow,
        dynamic,
        with_keys,
        location,
        line: None, // filled in by resolve_uses_lines
    }
}

/// Recursively collect every `secrets.NAME` reference from all string scalars.
fn collect_secrets(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::String(s) => {
            for cap in secret_regex().captures_iter(s) {
                out.insert(cap[1].to_string());
            }
        }
        Value::Sequence(seq) => seq.iter().for_each(|x| collect_secrets(x, out)),
        Value::Mapping(m) => m.iter().for_each(|(k, val)| {
            collect_secrets(k, out);
            collect_secrets(val, out);
        }),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn one_use(src: &str) -> ActionUse {
        let wf = parse(src).expect("parses");
        assert_eq!(wf.uses.len(), 1, "expected exactly one `uses:`");
        wf.uses.into_iter().next().unwrap()
    }

    #[test]
    fn extracts_action_and_with_keys() {
        let u = one_use(
            r#"
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/setup-node@v4
        with:
          node-version: 20
          cache: npm
"#,
        );
        assert_eq!(u.action, ActionRef::parse("actions/setup-node@v4"));
        assert_eq!(
            u.with_keys,
            vec!["node-version".to_string(), "cache".to_string()]
        );
        assert_eq!(
            u.location,
            Location {
                job: "build".into(),
                step: Some(0)
            }
        );
        assert!(!u.dynamic && !u.reusable_workflow);
    }

    #[test]
    fn a_comment_that_looks_like_uses_is_ignored() {
        // Proves we parse YAML, not raw text: this `uses:` lives in a comment.
        let wf = parse(
            r#"
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo hi   # uses: evil/action@v1
"#,
        )
        .unwrap();
        assert!(
            wf.uses.is_empty(),
            "a commented-out uses must not be extracted"
        );
    }

    #[test]
    fn dynamic_ref_is_flagged_not_parsed() {
        let u = one_use(
            r#"
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${{ matrix.ref }}
"#,
        );
        assert!(u.dynamic);
        assert_eq!(u.action, None, "dynamic refs are never statically checked");
    }

    #[test]
    fn local_and_docker_uses_are_not_actions() {
        let local = one_use(
            "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: ./.github/actions/setup\n",
        );
        assert_eq!(local.action, None);
        assert!(!local.dynamic);

        let docker = one_use(
            "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: docker://alpine:3.20\n",
        );
        assert_eq!(docker.action, None);
    }

    #[test]
    fn reusable_workflow_is_marked() {
        let u = one_use(
            r#"
jobs:
  call:
    uses: octo/repo/.github/workflows/ci.yml@v2
    with:
      env: prod
"#,
        );
        assert!(u.reusable_workflow);
        assert_eq!(
            u.location,
            Location {
                job: "call".into(),
                step: None
            }
        );
        // ref existence is still checkable against octo/repo@v2
        assert_eq!(
            u.action
                .as_ref()
                .map(|a| (a.owner.as_str(), a.repo.as_str(), a.git_ref.as_str())),
            Some(("octo", "repo", "v2"))
        );
    }

    #[test]
    fn secrets_are_collected_from_everywhere() {
        let wf = parse(
            r#"
jobs:
  deploy:
    runs-on: ubuntu-latest
    env:
      TOK: ${{ secrets.ENV_TOKEN }}
    steps:
      - if: ${{ secrets.GATE }}
        uses: some/deployer@v1
        with:
          key: ${{ secrets.WITH_TOKEN }}
      - run: |
          echo "deploying with ${{ secrets.RUN_TOKEN }}"
"#,
        )
        .unwrap();
        let got: Vec<&str> = wf.secret_refs.iter().map(String::as_str).collect();
        assert_eq!(got, vec!["ENV_TOKEN", "GATE", "RUN_TOKEN", "WITH_TOKEN"]);
    }

    #[test]
    fn malformed_yaml_is_a_clean_error() {
        let err = parse("jobs: [this: is: not: valid").unwrap_err();
        assert!(matches!(err, ParseError::Yaml(_)), "got {err:?}");
    }

    #[test]
    fn a_file_without_jobs_is_not_a_workflow() {
        assert_eq!(
            parse("name: just a config\nvalue: 1\n").unwrap_err(),
            ParseError::NotAWorkflow
        );
        // valid YAML scalar, still not a workflow
        assert_eq!(parse("hello").unwrap_err(), ParseError::NotAWorkflow);
    }

    #[test]
    fn handles_multiple_jobs_and_steps() {
        let wf = parse(
            r#"
jobs:
  a:
    runs-on: x
    steps:
      - uses: actions/checkout@v4
      - run: make
  b:
    runs-on: x
    steps:
      - uses: actions/setup-go@v5
"#,
        )
        .unwrap();
        assert_eq!(wf.uses.len(), 2);
        assert_eq!(
            wf.uses[0].location,
            Location {
                job: "a".into(),
                step: Some(0)
            }
        );
        assert_eq!(
            wf.uses[1].location,
            Location {
                job: "b".into(),
                step: Some(0)
            }
        );
    }

    #[test]
    fn reports_the_exact_source_line_of_each_uses() {
        let wf = parse(
            "jobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v4\n      - run: make\n      - uses: actions/setup-go@v5\n",
        )
        .unwrap();
        assert_eq!(wf.uses[0].line, Some(5));
        assert_eq!(wf.uses[1].line, Some(7));
    }

    #[test]
    fn duplicate_uses_get_distinct_lines() {
        // The same action twice must not both report the first line.
        let wf = parse(
            "jobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/checkout@v4\n",
        )
        .unwrap();
        assert_eq!(wf.uses[0].line, Some(5));
        assert_eq!(wf.uses[1].line, Some(6));
    }

    #[test]
    fn quoted_and_commented_uses_lines_still_resolve() {
        let wf = parse(
            "jobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: \"actions/checkout@v4\" # pinned\n",
        )
        .unwrap();
        assert_eq!(wf.uses[0].line, Some(5));
    }

    #[test]
    fn secret_lines_are_recorded() {
        let wf = parse(
            "jobs:\n  b:\n    runs-on: x\n    steps:\n      - run: deploy ${{ secrets.DEPLOY_KEY }}\n",
        )
        .unwrap();
        assert_eq!(wf.secret_lines.get("DEPLOY_KEY"), Some(&5));
    }

    #[test]
    fn pinned_detection_distinguishes_sha_from_tag() {
        let sha = "a".repeat(40);
        let pinned = one_use(&format!(
            "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@{sha}\n"
        ));
        assert!(pinned.is_pinned());

        let tagged =
            one_use("jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v4\n");
        assert!(!tagged.is_pinned(), "a mutable tag is not pinned");

        // A short SHA is also mutable-adjacent: only full 40-char SHAs count.
        let short = one_use(
            "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@a1b2c3d\n",
        );
        assert!(!short.is_pinned());
    }

    #[test]
    fn empty_or_no_secrets_yields_empty_set() {
        let wf = parse("jobs:\n  b:\n    runs-on: x\n    steps:\n      - run: echo hi\n").unwrap();
        assert!(wf.secret_refs.is_empty());
        assert!(wf.uses.is_empty());
    }
}
