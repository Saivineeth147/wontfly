//! GitHub-backed [`StateProvider`] for preflight.
//!
//! All I/O lives here. Every method degrades instead of failing: a network error,
//! rate-limit, or permission problem becomes `Unknown` / `None` / `Unavailable` —
//! never a panic and never a false positive. We read secret *names* only; values
//! are never requested, so they can't leak.

use std::collections::{BTreeMap, BTreeSet};

use preflight_core::ActionRef;
use preflight_core::check::{RefStatus, SecretVisibility, StateProvider};
use preflight_core::workflow::ParsedWorkflow;

/// A thin GitHub REST client. The base URL is injectable so tests point it at a
/// `wiremock` server and never touch the network.
pub struct GitHubClient {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl GitHubClient {
    /// Client against the public GitHub API. `token` (from `GITHUB_TOKEN`/`gh`)
    /// lifts the 60/hr unauthenticated rate limit and reaches private repos.
    pub fn new(token: Option<String>) -> Self {
        Self::with_base("https://api.github.com".to_string(), token)
    }

    pub fn with_base(base: String, token: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("preflight")
            .build()
            .expect("reqwest client builds");
        GitHubClient { http, base, token }
    }

    async fn get(&self, path: &str) -> reqwest::Result<reqwest::Response> {
        let mut req = self
            .http
            .get(format!("{}/{path}", self.base))
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        req.send().await
    }

    /// Does `owner/repo@git_ref` resolve to a real commit? 404/422 → Missing;
    /// anything we can't interpret (rate-limit, 5xx, offline) → Unknown.
    pub async fn commit_exists(&self, owner: &str, repo: &str, git_ref: &str) -> RefStatus {
        self.resolve_commit(owner, repo, git_ref).await.0
    }

    /// Resolve a ref to its commit SHA, alongside its existence status.
    ///
    /// The SHA is what `--pin` writes back: it is the immutable identity of the
    /// code a mutable tag currently points at. A malformed SHA is discarded rather
    /// than written into someone's workflow.
    pub async fn resolve_commit(
        &self,
        owner: &str,
        repo: &str,
        git_ref: &str,
    ) -> (RefStatus, Option<String>) {
        match self
            .get(&format!("repos/{owner}/{repo}/commits/{git_ref}"))
            .await
        {
            Ok(resp) => match resp.status().as_u16() {
                200 => {
                    let sha = resp
                        .json::<CommitResponse>()
                        .await
                        .ok()
                        .map(|c| c.sha)
                        .filter(|s| preflight_core::workflow::is_commit_sha(s));
                    (RefStatus::Exists, sha)
                }
                404 | 422 => (RefStatus::Missing, None),
                _ => (RefStatus::Unknown, None),
            },
            Err(_) => (RefStatus::Unknown, None),
        }
    }

    /// Inputs declared by the live `action.yml`/`action.yaml` at `git_ref`. `None`
    /// when the file doesn't exist (docker/composite with no inputs) or can't be
    /// fetched — in which case input validation is skipped rather than guessed.
    pub async fn action_inputs(
        &self,
        owner: &str,
        repo: &str,
        git_ref: &str,
    ) -> Option<BTreeSet<String>> {
        for file in ["action.yml", "action.yaml"] {
            if let Ok(resp) = self
                .get(&format!(
                    "repos/{owner}/{repo}/contents/{file}?ref={git_ref}"
                ))
                .await
                && resp.status().is_success()
                && let Ok(body) = resp.json::<ContentsResponse>().await
                && let Some(text) = decode_content(&body.content)
            {
                return Some(parse_action_inputs(&text));
            }
        }
        None
    }

    /// Names of secrets configured on the repo. Anything but a clean success
    /// (403 without admin, offline, …) → `Unavailable`, so the secret check is
    /// skipped instead of producing a false "not configured".
    pub async fn list_secret_names(&self, owner: &str, repo: &str) -> SecretVisibility {
        if let Ok(resp) = self
            .get(&format!(
                "repos/{owner}/{repo}/actions/secrets?per_page=100"
            ))
            .await
            && resp.status().is_success()
            && let Ok(body) = resp.json::<SecretsResponse>().await
        {
            return SecretVisibility::Known(body.secrets.into_iter().map(|s| s.name).collect());
        }
        SecretVisibility::Unavailable
    }

    /// Resolve everything a check needs for `wf` (whose secrets live in
    /// `owner/repo`) into an in-memory [`ResolvedState`]. Action refs are fetched
    /// once each (deduplicated); secrets are fetched only if the workflow uses any.
    pub async fn resolve(&self, repo: Option<(&str, &str)>, wf: &ParsedWorkflow) -> ResolvedState {
        // Deduplicate first: the same action used in ten steps is one fetch.
        let mut distinct: BTreeMap<String, (&ActionRef, bool)> = BTreeMap::new();
        for u in &wf.uses {
            let Some(action) = &u.action else { continue };
            let entry = distinct
                .entry(action_key(action))
                .or_insert((action, u.reusable_workflow));
            // If any occurrence is a plain action, its inputs are worth fetching.
            entry.1 &= u.reusable_workflow;
        }

        // All action lookups run concurrently — a workflow with a dozen distinct
        // actions resolves in about the time of the slowest one, not their sum.
        let lookups = distinct
            .into_iter()
            .map(|(key, (action, reusable))| async move {
                let (status, sha) = self
                    .resolve_commit(&action.owner, &action.repo, &action.git_ref)
                    .await;
                let declared = if status == RefStatus::Exists && !reusable {
                    self.action_inputs(&action.owner, &action.repo, &action.git_ref)
                        .await
                } else {
                    None
                };
                (key, status, sha, declared, reusable)
            });

        let needs_secrets = wf.secret_refs.iter().any(|s| s != "GITHUB_TOKEN");
        let secrets_fut = async {
            match (needs_secrets, repo) {
                (true, Some((owner, name))) => self.list_secret_names(owner, name).await,
                // We couldn't determine the repo, so we can't list its secrets —
                // skip rather than emit a false "not configured".
                (true, None) => SecretVisibility::Unavailable,
                (false, _) => SecretVisibility::Known(BTreeSet::new()),
            }
        };

        let (resolved, secrets) = futures::join!(futures::future::join_all(lookups), secrets_fut);

        let mut refs = BTreeMap::new();
        let mut shas = BTreeMap::new();
        let mut inputs = BTreeMap::new();
        for (key, status, sha, declared, reusable) in resolved {
            refs.insert(key.clone(), status);
            if let Some(sha) = sha {
                shas.insert(key.clone(), sha);
            }
            if status == RefStatus::Exists && !reusable {
                inputs.insert(key, declared);
            }
        }

        ResolvedState {
            refs,
            shas,
            inputs,
            secrets,
        }
    }
}

/// Live GitHub state, resolved once, exposed to the (pure, sync) check engine.
pub struct ResolvedState {
    refs: BTreeMap<String, RefStatus>,
    shas: BTreeMap<String, String>,
    inputs: BTreeMap<String, Option<BTreeSet<String>>>,
    secrets: SecretVisibility,
}

impl ResolvedState {
    /// The commit SHA a resolved action ref points at, for `--pin`.
    pub fn sha_for(&self, action: &ActionRef) -> Option<&str> {
        self.shas.get(&action_key(action)).map(String::as_str)
    }
}

fn action_key(a: &ActionRef) -> String {
    format!("{}/{}@{}", a.owner, a.repo, a.git_ref)
}

impl StateProvider for ResolvedState {
    fn action_ref_exists(&self, action: &ActionRef) -> RefStatus {
        self.refs
            .get(&action_key(action))
            .copied()
            .unwrap_or(RefStatus::Unknown)
    }
    fn action_inputs(&self, action: &ActionRef) -> Option<BTreeSet<String>> {
        self.inputs.get(&action_key(action)).cloned().flatten()
    }
    fn configured_secrets(&self) -> SecretVisibility {
        self.secrets.clone()
    }
}

fn decode_content(b64: &str) -> Option<String> {
    use base64::Engine;
    // The contents API wraps base64 at 60 cols; strip whitespace before decoding.
    let cleaned: String = b64.split_whitespace().collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .ok()?;
    String::from_utf8(bytes).ok()
}

fn parse_action_inputs(yaml: &str) -> BTreeSet<String> {
    let Ok(value) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(yaml) else {
        return BTreeSet::new();
    };
    let Some(inputs) = value
        .as_mapping()
        .and_then(|m| m.get("inputs"))
        .and_then(|i| i.as_mapping())
    else {
        return BTreeSet::new();
    };
    inputs
        .iter()
        .filter_map(|(k, _)| k.as_str().map(String::from))
        .collect()
}

#[derive(serde::Deserialize)]
struct CommitResponse {
    sha: String,
}

#[derive(serde::Deserialize)]
struct ContentsResponse {
    content: String,
}

#[derive(serde::Deserialize)]
struct SecretsResponse {
    secrets: Vec<SecretName>,
}

#[derive(serde::Deserialize)]
struct SecretName {
    name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }
    fn client(base: String) -> GitHubClient {
        GitHubClient::with_base(base, None)
    }

    #[tokio::test]
    async fn commit_exists_maps_status_codes() {
        let server = MockServer::start().await;
        for (r#ref, code) in [("v4", 200u16), ("v99", 422), ("boom", 500)] {
            Mock::given(method("GET"))
                .and(path(format!("/repos/actions/checkout/commits/{ref}")))
                .respond_with(ResponseTemplate::new(code))
                .mount(&server)
                .await;
        }
        let c = client(server.uri());
        assert_eq!(
            c.commit_exists("actions", "checkout", "v4").await,
            RefStatus::Exists
        );
        assert_eq!(
            c.commit_exists("actions", "checkout", "v99").await,
            RefStatus::Missing
        );
        // 500 (transient) must not be reported as Missing.
        assert_eq!(
            c.commit_exists("actions", "checkout", "boom").await,
            RefStatus::Unknown
        );
    }

    #[tokio::test]
    async fn offline_is_unknown_not_a_crash() {
        // Nothing listening on this port → connection error → Unknown, no panic.
        let c = client("http://127.0.0.1:1".to_string());
        assert_eq!(c.commit_exists("a", "b", "v1").await, RefStatus::Unknown);
    }

    #[tokio::test]
    async fn resolve_commit_returns_the_sha_for_pinning() {
        let server = MockServer::start().await;
        let sha = "1".repeat(40);
        Mock::given(method("GET"))
            .and(path("/repos/actions/checkout/commits/v4"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "sha": sha })),
            )
            .mount(&server)
            .await;
        let (status, got) = client(server.uri())
            .resolve_commit("actions", "checkout", "v4")
            .await;
        assert_eq!(status, RefStatus::Exists);
        assert_eq!(got.as_deref(), Some(sha.as_str()));
    }

    #[tokio::test]
    async fn a_malformed_sha_is_never_written_back() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/a/b/commits/v1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "sha": "nope" })),
            )
            .mount(&server)
            .await;
        let (status, got) = client(server.uri()).resolve_commit("a", "b", "v1").await;
        assert_eq!(status, RefStatus::Exists);
        assert_eq!(got, None, "a non-SHA must not reach --pin");
    }

    #[tokio::test]
    async fn action_inputs_parsed_from_live_action_yml() {
        let server = MockServer::start().await;
        let yaml =
            "name: x\ninputs:\n  node-version:\n    description: v\n  cache:\n    description: c\n";
        Mock::given(method("GET"))
            .and(path("/repos/actions/setup-node/contents/action.yml"))
            .and(query_param("ref", "v4"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "content": b64(yaml) })),
            )
            .mount(&server)
            .await;
        let c = client(server.uri());
        let got = c
            .action_inputs("actions", "setup-node", "v4")
            .await
            .expect("inputs");
        assert!(
            got.contains("node-version") && got.contains("cache"),
            "got {got:?}"
        );
    }

    #[tokio::test]
    async fn missing_action_yml_is_none_so_input_check_skips() {
        let server = MockServer::start().await; // no mounts → 404 for both action.yml/.yaml
        let c = client(server.uri());
        assert_eq!(c.action_inputs("a", "b", "v1").await, None);
    }

    #[tokio::test]
    async fn secrets_are_listed_by_name() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/o/r/actions/secrets"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_count": 2,
                "secrets": [{ "name": "DEPLOY_KEY" }, { "name": "NPM_TOKEN" }]
            })))
            .mount(&server)
            .await;
        match client(server.uri()).list_secret_names("o", "r").await {
            SecretVisibility::Known(names) => {
                assert!(names.contains("DEPLOY_KEY") && names.contains("NPM_TOKEN"));
            }
            other => panic!("expected Known, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn secrets_403_is_unavailable_not_a_guess() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/o/r/actions/secrets"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        assert_eq!(
            client(server.uri()).list_secret_names("o", "r").await,
            SecretVisibility::Unavailable
        );
    }
}
