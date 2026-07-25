//! Rewrite mutable action references to immutable commit SHAs.
//!
//! `uses: actions/checkout@v4` becomes
//! `uses: actions/checkout@<sha> # v4`, which is the control every GitHub Actions
//! hardening guide puts first: a tag can be repointed at new code by anyone with
//! write access to the action's repo, and that is precisely how the
//! tj-actions/changed-files compromise reached ~23,000 repositories. The trailing
//! comment keeps the human-readable version, matching what Renovate and Dependabot
//! emit so they keep working afterwards.
//!
//! This module is pure text-in/text-out: resolving refs to SHAs is I/O and happens
//! in the caller, so the rewrite itself is fully testable offline.

use std::collections::BTreeMap;

/// A rewrite to apply: the `uses:` value to replace, and the SHA to pin it to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// The original `uses:` value, e.g. `actions/checkout@v4`.
    pub raw: String,
    /// The resolved 40-character commit SHA.
    pub sha: String,
}

/// Apply `pins` to `source`, returning the new text and how many lines changed.
///
/// Only `uses:` lines are touched, and only when the value matches a pin exactly —
/// comments, strings elsewhere, and already-pinned refs are left alone. Indentation,
/// quoting style, and line endings are preserved.
pub fn pin_source(source: &str, pins: &[Pin]) -> (String, usize) {
    let by_raw: BTreeMap<&str, &str> = pins
        .iter()
        .map(|p| (p.raw.as_str(), p.sha.as_str()))
        .collect();

    let mut changed = 0;
    let mut out = String::with_capacity(source.len() + pins.len() * 48);
    for (i, line) in source.lines().enumerate() {
        match rewrite_line(line, &by_raw) {
            Some(new_line) => {
                changed += 1;
                out.push_str(&new_line);
            }
            None => out.push_str(line),
        }
        // Keep the original trailing-newline shape: only add one if the source had
        // a line after this, or ended with a newline.
        if i + 1 < source.lines().count() || source.ends_with('\n') {
            out.push('\n');
        }
    }
    (out, changed)
}

/// Rewrite one `uses:` line, or `None` to leave it untouched.
fn rewrite_line(line: &str, by_raw: &BTreeMap<&str, &str>) -> Option<String> {
    let indent_len = line.len() - line.trim_start().len();
    let (indent, rest) = line.split_at(indent_len);

    // Preserve a leading list dash.
    let (dash, rest) = match rest.strip_prefix("- ") {
        Some(r) => ("- ", r),
        None => ("", rest),
    };
    let after_key = rest.strip_prefix("uses:")?;

    // Split off an existing trailing comment so we can replace it wholesale.
    let (value_part, _) = match after_key.find(" #") {
        Some(h) => (&after_key[..h], &after_key[h..]),
        None => (after_key, ""),
    };
    let value = value_part.trim();
    let unquoted = value.trim_matches(['"', '\'']);

    let sha = by_raw.get(unquoted)?;
    let version = unquoted.rsplit_once('@')?.1;
    let repo = unquoted.rsplit_once('@')?.0;

    Some(format!("{indent}{dash}uses: {repo}@{sha} # {version}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn pin(raw: &str, sha: &str) -> Pin {
        Pin {
            raw: raw.into(),
            sha: sha.into(),
        }
    }
    const SHA: &str = "11111111111111111111111111111111111111aa";

    #[test]
    fn pins_a_tag_and_keeps_the_version_as_a_comment() {
        let src = "jobs:\n  b:\n    steps:\n      - uses: actions/checkout@v4\n";
        let (out, n) = pin_source(src, &[pin("actions/checkout@v4", SHA)]);
        assert_eq!(n, 1);
        assert!(
            out.contains(&format!("- uses: actions/checkout@{SHA} # v4")),
            "got:\n{out}"
        );
    }

    #[test]
    fn preserves_indentation_and_the_rest_of_the_file() {
        let src = "jobs:\n  b:\n    steps:\n      - uses: actions/checkout@v4\n      - run: make\n";
        let (out, _) = pin_source(src, &[pin("actions/checkout@v4", SHA)]);
        assert!(out.starts_with("jobs:\n  b:\n    steps:\n"));
        assert!(out.ends_with("      - run: make\n"));
        assert!(out.contains("      - uses: actions/checkout@"));
    }

    #[test]
    fn replaces_a_stale_trailing_comment_instead_of_duplicating_it() {
        let src = "jobs:\n  b:\n    steps:\n      - uses: actions/checkout@v4 # v3\n";
        let (out, _) = pin_source(src, &[pin("actions/checkout@v4", SHA)]);
        assert!(out.contains("# v4"), "got:\n{out}");
        assert!(!out.contains("# v3"), "stale comment must be replaced");
    }

    #[test]
    fn leaves_unrelated_and_unresolved_uses_alone() {
        let src = "jobs:\n  b:\n    steps:\n      - uses: other/action@v1\n      - run: echo uses: fake@v1\n";
        let (out, n) = pin_source(src, &[pin("actions/checkout@v4", SHA)]);
        assert_eq!(n, 0);
        assert_eq!(out, src, "nothing matched, so nothing may change");
    }

    #[test]
    fn handles_quoted_values() {
        let src = "jobs:\n  b:\n    steps:\n      - uses: \"actions/checkout@v4\"\n";
        let (out, n) = pin_source(src, &[pin("actions/checkout@v4", SHA)]);
        assert_eq!(n, 1);
        assert!(out.contains(&format!("uses: actions/checkout@{SHA} # v4")));
    }

    #[test]
    fn rewrites_every_occurrence_of_the_same_action() {
        let src = "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@v4\n  b:\n    steps:\n      - uses: actions/checkout@v4\n";
        let (out, n) = pin_source(src, &[pin("actions/checkout@v4", SHA)]);
        assert_eq!(n, 2);
        assert_eq!(out.matches(SHA).count(), 2);
    }

    #[test]
    fn a_file_without_trailing_newline_stays_that_way() {
        let src = "jobs:\n  b:\n    steps:\n      - uses: actions/checkout@v4";
        let (out, _) = pin_source(src, &[pin("actions/checkout@v4", SHA)]);
        assert!(!out.ends_with('\n'), "must not invent a trailing newline");
    }
}
