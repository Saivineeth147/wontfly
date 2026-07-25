//! CI-safe integration tests. Nothing here touches the real network: the online
//! paths point `PREFLIGHT_API_BASE` at a local `wiremock` server, and the rest run
//! with `--offline`.

use assert_cmd::Command;
use predicates::prelude::*;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn preflight() -> Command {
    Command::cargo_bin("preflight").expect("binary builds")
}

/// A workflow file in its own temp dir, returned with the dir kept alive.
fn workflow(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("wf.yml");
    std::fs::write(&file, contents).expect("write");
    (dir, file)
}

const SHA: &str = "11d5960a326750d5838078e36cf38b85af677262";
const ONE_ACTION: &str =
    "jobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v4\n";

/// A mock GitHub that resolves every ref to `SHA`. Everything else 404s, so the
/// input and secret checks skip rather than guess.
async fn mock_github() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/repos/.+/commits/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "sha": SHA })))
        .mount(&server)
        .await;
    server
}

#[test]
fn help_exits_zero() {
    preflight().arg("--help").assert().success();
}

#[test]
fn offline_valid_file_is_clean() {
    let (_d, file) = workflow("jobs:\n  b:\n    runs-on: x\n    steps:\n      - run: echo hi\n");
    preflight().arg("--offline").arg(&file).assert().success();
}

#[test]
fn malformed_file_exits_one_and_reports() {
    let (_d, file) = workflow("jobs: [this: is: : not");
    preflight()
        .arg("--offline")
        .arg(&file)
        .assert()
        .failure()
        .code(1)
        .stdout(predicate::str::contains("could not parse"));
}

#[test]
fn missing_explicit_path_is_a_tool_error() {
    preflight()
        .arg("--offline")
        .arg("/no/such/workflow.yml")
        .assert()
        .failure()
        .code(2);
}

#[test]
fn pin_with_offline_is_rejected_rather_than_silently_doing_nothing() {
    let (_d, file) = workflow(ONE_ACTION);
    preflight()
        .arg("--pin")
        .arg("--offline")
        .arg(&file)
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("--pin needs network"));
}

#[tokio::test]
async fn pin_rewrites_the_file_to_a_sha() {
    let server = mock_github().await;
    let (_d, file) = workflow(ONE_ACTION);

    preflight()
        .env("PREFLIGHT_API_BASE", server.uri())
        .arg("--pin")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("pinned 1 action"));

    let after = std::fs::read_to_string(&file).expect("read back");
    assert!(
        after.contains(&format!("uses: actions/checkout@{SHA} # v4")),
        "file was not pinned:\n{after}"
    );
}

#[tokio::test]
async fn pinning_twice_is_a_no_op() {
    let server = mock_github().await;
    let (_d, file) = workflow(ONE_ACTION);
    let base = server.uri();

    preflight()
        .env("PREFLIGHT_API_BASE", &base)
        .arg("--pin")
        .arg(&file)
        .assert()
        .success();
    let once = std::fs::read_to_string(&file).expect("read");

    preflight()
        .env("PREFLIGHT_API_BASE", &base)
        .arg("--pin")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("nothing to pin"));

    assert_eq!(
        once,
        std::fs::read_to_string(&file).expect("read"),
        "a second --pin must not rewrite an already-pinned file"
    );
}

#[tokio::test]
async fn require_pinned_warns_but_does_not_fail_the_build() {
    let server = mock_github().await;
    let (_d, file) = workflow(ONE_ACTION);

    // A warning must never change the exit code — only errors gate CI.
    preflight()
        .env("PREFLIGHT_API_BASE", server.uri())
        .arg("--require-pinned")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("not pinned to a commit SHA"));
}

#[tokio::test]
async fn json_output_is_wellformed_and_carries_line_numbers() {
    let server = MockServer::start().await;
    // Every ref 404s -> an `action-version` error on a known line.
    Mock::given(method("GET"))
        .and(path_regex(r"^/repos/.+/commits/.+$"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let (_d, file) = workflow(ONE_ACTION);

    let out = preflight()
        .env("PREFLIGHT_API_BASE", server.uri())
        .arg("--json")
        .arg(&file)
        .assert()
        .failure()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let doc: serde_json::Value = serde_json::from_slice(&out).expect("valid JSON");
    let first = &doc["findings"][0];
    assert_eq!(first["check"], "action-version");
    assert_eq!(first["severity"], "error");
    assert_eq!(first["line"], 5);
}
