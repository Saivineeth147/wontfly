//! `preflight` — catch CI-config errors before you push.
//!
//! Pipeline: discover workflow files → parse (pure) → resolve live GitHub state
//! (the one I/O step) → check (pure) → render. Exit `0` clean, `1` on any error
//! finding (for CI gating), `2` on a tool error.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

use clap::Parser;
use preflight_core::check::{Finding, Options, Severity, check_workflow_with};
use preflight_core::pin::{Pin, pin_source};
use preflight_core::workflow::parse;
use preflight_github::GitHubClient;

#[derive(Parser)]
#[command(
    name = "preflight",
    version,
    about = "Catch CI-config errors before you push."
)]
struct Cli {
    /// Workflow files or directories to check (default: .github/workflows).
    paths: Vec<PathBuf>,
    /// owner/repo used for the secret check (default: detected from `git remote`).
    #[arg(long)]
    repo: Option<String>,
    /// Machine-readable output.
    #[arg(long)]
    json: bool,
    /// Skip all network checks — parse/validate only.
    #[arg(long)]
    offline: bool,
    /// Warn about actions referenced by a mutable tag or branch instead of a
    /// commit SHA (the top supply-chain hardening control for Actions).
    #[arg(long)]
    require_pinned: bool,
    /// Rewrite action refs in place to the commit SHA they currently point at,
    /// keeping the version as a trailing comment. Implies --require-pinned.
    #[arg(long)]
    pin: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("preflight: {msg}");
            ExitCode::from(2)
        }
    }
}

struct FileResult {
    file: String,
    findings: Vec<Finding>,
    parse_error: Option<String>,
}

async fn run(cli: Cli) -> Result<ExitCode, String> {
    if cli.pin && cli.offline {
        return Err("--pin needs network access to resolve SHAs (drop --offline)".to_string());
    }
    let files = discover(&cli.paths).map_err(|e| e.to_string())?;
    if files.is_empty() {
        return Err("no workflow files found (looked in .github/workflows)".to_string());
    }

    let token = if cli.offline { None } else { detect_token() };
    let repo = cli
        .repo
        .as_deref()
        .and_then(parse_repo_slug)
        .or_else(|| if cli.offline { None } else { detect_repo() });
    let client = make_client(token);
    let options = Options {
        require_pinned: cli.require_pinned || cli.pin,
    };

    let mut results = Vec::new();
    let mut pinned_total = 0usize;
    for file in &files {
        let src = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let result = match parse(&src) {
            Err(e) => FileResult {
                file: file.display().to_string(),
                findings: Vec::new(),
                parse_error: Some(e.to_string()),
            },
            Ok(wf) => {
                let findings = if cli.offline {
                    Vec::new()
                } else {
                    let repo_ref = repo.as_ref().map(|(o, r)| (o.as_str(), r.as_str()));
                    let state = client.resolve(repo_ref, &wf).await;

                    if cli.pin {
                        // Pin every unpinned action to the SHA its tag resolves to
                        // right now. Only refs we actually resolved are rewritten.
                        let pins: Vec<Pin> = wf
                            .uses
                            .iter()
                            .filter(|u| !u.is_pinned() && !u.reusable_workflow)
                            .filter_map(|u| {
                                let action = u.action.as_ref()?;
                                Some(Pin {
                                    raw: u.raw.clone(),
                                    sha: state.sha_for(action)?.to_string(),
                                })
                            })
                            .collect();
                        if !pins.is_empty() {
                            let (new_src, n) = pin_source(&src, &pins);
                            if n > 0 {
                                fs::write(file, &new_src)
                                    .map_err(|e| format!("{}: {e}", file.display()))?;
                                pinned_total += n;
                                println!("pinned {n} action(s) in {}", file.display());
                            }
                        }
                    }

                    check_workflow_with(&wf, &state, options)
                };
                FileResult {
                    file: file.display().to_string(),
                    findings,
                    parse_error: None,
                }
            }
        };
        results.push(result);
    }

    // After a successful --pin the workflow is now pinned, so the warnings we just
    // fixed would be stale noise. Report the rewrite instead.
    if cli.pin {
        results
            .iter_mut()
            .for_each(|r| r.findings.retain(|f| f.check != "action-pinned"));
        if pinned_total == 0 {
            println!("nothing to pin — every action already references a commit SHA");
        }
    }

    if cli.json {
        render_json(&results);
    } else {
        render_human(&results);
    }

    let has_error = results.iter().any(|r| {
        r.parse_error.is_some() || r.findings.iter().any(|f| f.severity == Severity::Error)
    });
    Ok(if has_error {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

// ---- discovery -------------------------------------------------------------

fn discover(paths: &[PathBuf]) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if paths.is_empty() {
        let dir = PathBuf::from(".github/workflows");
        if dir.is_dir() {
            collect_dir(&dir, &mut out)?;
        }
    } else {
        for target in paths {
            if target.is_dir() {
                collect_dir(target, &mut out)?;
            } else if target.is_file() {
                out.push(target.clone());
            } else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("path not found: {}", target.display()),
                ));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn collect_dir(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let is_yaml = matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yml") | Some("yaml")
        );
        if path.is_file() && is_yaml {
            out.push(path);
        }
    }
    Ok(())
}

// ---- environment detection -------------------------------------------------

fn detect_token() -> Option<String> {
    for var in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(t) = env::var(var)
            && !t.is_empty()
        {
            return Some(t);
        }
    }
    let out = Command::new("gh").args(["auth", "token"]).output().ok()?;
    if out.status.success() {
        let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !token.is_empty() {
            return Some(token);
        }
    }
    None
}

fn detect_repo() -> Option<(String, String)> {
    let out = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_repo_url(String::from_utf8_lossy(&out.stdout).trim())
}

fn parse_repo_url(url: &str) -> Option<(String, String)> {
    // handles git@github.com:owner/repo.git and https://github.com/owner/repo(.git)
    let (_, after) = url.split_once("github.com")?;
    parse_repo_slug(after.trim_start_matches([':', '/']))
}

fn parse_repo_slug(slug: &str) -> Option<(String, String)> {
    let (owner, repo) = slug.split_once('/')?;
    let repo = repo.trim_end_matches(".git");
    (!owner.is_empty() && !repo.is_empty()).then(|| (owner.to_string(), repo.to_string()))
}

fn make_client(token: Option<String>) -> GitHubClient {
    // Hidden override so integration tests can point at a mock server.
    match env::var("PREFLIGHT_API_BASE") {
        Ok(base) if !base.is_empty() => GitHubClient::with_base(base, token),
        _ => GitHubClient::new(token),
    }
}

// ---- rendering -------------------------------------------------------------

const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const GREEN: &str = "\x1b[32m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

fn paint(text: &str, color: &str, tty: bool) -> String {
    if tty {
        format!("{color}{text}{RESET}")
    } else {
        text.to_string()
    }
}

fn location(f: &Finding) -> String {
    match &f.location {
        None => String::new(),
        Some(l) => {
            let step = l.step.map(|s| format!(":{s}")).unwrap_or_default();
            format!(" [{}{step}]", l.job)
        }
    }
}

/// `file:line` when we resolved a line, else just the file — the clickable prefix
/// editors and CI annotations expect.
fn file_ref(file: &str, f: &Finding) -> String {
    match f.line {
        Some(n) => format!("{file}:{n}"),
        None => file.to_string(),
    }
}

fn render_human(results: &[FileResult]) {
    let tty = std::io::stdout().is_terminal();
    let (mut errors, mut warnings) = (0u32, 0u32);
    for r in results {
        if let Some(e) = &r.parse_error {
            errors += 1;
            println!(
                "{}\n  {} could not parse: {e}",
                r.file,
                paint("✗", RED, tty)
            );
            continue;
        }
        if r.findings.is_empty() {
            println!("{} {}", paint("✓", GREEN, tty), r.file);
            continue;
        }
        for f in &r.findings {
            let (mark, color) = match f.severity {
                Severity::Error => {
                    errors += 1;
                    ("✗", RED)
                }
                Severity::Warning => {
                    warnings += 1;
                    ("⚠", YELLOW)
                }
            };
            // `path/to/file.yml:12` leads the line so editors and terminals can
            // jump straight to it.
            println!(
                "{} {} {}{}",
                paint(&file_ref(&r.file, f), DIM, tty),
                paint(mark, color, tty),
                f.message,
                paint(&location(f), DIM, tty)
            );
        }
    }
    eprintln!();
    if errors == 0 && warnings == 0 {
        eprintln!("{}", paint("all clear", GREEN, tty));
    } else {
        eprintln!("{errors} error(s), {warnings} warning(s)");
    }
}

fn render_json(results: &[FileResult]) {
    let mut items = Vec::new();
    for r in results {
        if let Some(e) = &r.parse_error {
            items.push(serde_json::json!({
                "file": r.file, "severity": "error", "check": "parse", "message": e
            }));
        }
        for f in &r.findings {
            items.push(serde_json::json!({
                "file": r.file,
                "line": f.line,
                "severity": match f.severity { Severity::Error => "error", Severity::Warning => "warning" },
                "check": f.check,
                "job": f.location.as_ref().map(|l| l.job.clone()),
                "step": f.location.as_ref().and_then(|l| l.step),
                "message": f.message,
            }));
        }
    }
    let doc = serde_json::json!({ "findings": items });
    println!(
        "{}",
        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
    );
}
