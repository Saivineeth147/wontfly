//! preflight-core — the reality layer for CI pre-flight checks.
//!
//! The wedge that a static linter (actionlint) structurally can't cover:
//! validating a workflow against what actually exists — action versions,
//! configured secrets, live `action.yml` inputs. This crate holds the
//! pure, model layer; network-backed checks live above it so the core
//! stays fast and unit-testable with no I/O.

pub mod check;
pub mod pin;
pub mod workflow;

/// A parsed `uses:` action reference, e.g. `actions/checkout@v4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRef {
    pub owner: String,
    pub repo: String,
    pub git_ref: String,
}

impl ActionRef {
    /// Parse `owner/repo@ref`. Returns `None` for local (`./`) or `docker://`
    /// references, or anything missing an owner, repo, or `@ref`.
    pub fn parse(uses: &str) -> Option<ActionRef> {
        let uses = uses.trim();
        if uses.starts_with("./") || uses.starts_with("docker://") {
            return None;
        }
        let (path, git_ref) = uses.split_once('@')?;
        let (owner, repo) = path.split_once('/')?;
        // A nested path like `owner/repo/subdir` keeps only the repo segment.
        let repo = repo.split('/').next().unwrap_or(repo);
        if owner.is_empty() || repo.is_empty() || git_ref.is_empty() {
            return None;
        }
        Some(ActionRef {
            owner: owner.to_string(),
            repo: repo.to_string(),
            git_ref: git_ref.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_ref() {
        assert_eq!(
            ActionRef::parse("actions/checkout@v4"),
            Some(ActionRef {
                owner: "actions".into(),
                repo: "checkout".into(),
                git_ref: "v4".into()
            })
        );
    }

    #[test]
    fn keeps_only_repo_from_nested_path() {
        let a = ActionRef::parse("github/codeql-action/analyze@v3").unwrap();
        assert_eq!(
            (a.owner.as_str(), a.repo.as_str(), a.git_ref.as_str()),
            ("github", "codeql-action", "v3")
        );
    }

    #[test]
    fn rejects_local_and_docker() {
        assert_eq!(ActionRef::parse("./.github/actions/foo"), None);
        assert_eq!(ActionRef::parse("docker://alpine:3"), None);
    }

    #[test]
    fn rejects_missing_ref() {
        assert_eq!(ActionRef::parse("actions/checkout"), None);
    }
}
