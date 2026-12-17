//! The files that wire the gates into the repository: the workflow, the hook and the rules
//! for people and agents. A job that was emptied or a hook that lost its first lines would
//! look active and do nothing, so these tests read the files themselves.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The lines of one job of `ci.yml`: from `  name:` to the next job.
fn job(name: &str) -> String {
    let workflow = read(".github/workflows/ci.yml");
    let heading = format!("  {name}:");
    let mut lines = workflow.lines().skip_while(|line| *line != heading);
    assert!(lines.next().is_some(), "ci.yml has no job `{name}`");
    let body: Vec<&str> = lines
        .take_while(|line| !line.starts_with("  ") || line.starts_with("   ") || line.is_empty())
        .collect();
    body.join("\n")
}

#[test]
fn runs_the_whole_check_in_the_rust_job_and_nothing_it_replaced() {
    let rust = job("rust");
    assert!(rust.contains("cargo xtask check"), "{rust}");
    for replaced in ["cargo fmt", "cargo clippy", "cargo test --workspace"] {
        assert!(
            !rust.contains(replaced),
            "{replaced} runs inside the check now"
        );
    }
    assert!(rust.contains("fetch-depth: 0"), "{rust}");
    assert!(rust.contains("llvm-tools"), "{rust}");
    assert!(rust.contains("cargo-llvm-cov@0.9.4"), "{rust}");
    assert!(rust.contains("timeout-minutes: 45"), "{rust}");
}

#[test]
fn pulls_the_images_before_the_check() {
    let rust = job("rust");
    let pull = rust.find("docker pull postgres:17-alpine").expect("pull");
    let check = rust.find("cargo xtask check").expect("check");
    assert!(pull < check);
}

#[test]
fn uploads_the_coverage_report_even_when_the_check_fails() {
    let rust = job("rust");
    let upload = rust.find("actions/upload-artifact").expect("upload step");
    let step = &rust[upload..];
    assert!(step.contains("if: always()"), "{step}");
    assert!(step.contains("target/coverage.lcov"), "{step}");
}

#[test]
fn compares_with_the_base_commit_and_never_with_nothing() {
    let rust = job("rust");
    assert!(
        rust.contains("github.event.pull_request.base.sha"),
        "{rust}"
    );
    assert!(rust.contains("github.event.before"), "{rust}");
    assert!(rust.contains("--base"), "{rust}");
}

#[test]
fn guards_every_pull_request_with_the_checker_of_the_base() {
    let guard = job("gate-guard");
    assert!(
        guard.contains("if: github.event_name == 'pull_request'"),
        "{guard}"
    );
    assert!(guard.contains("fetch-depth: 0"), "{guard}");
    assert!(guard.contains("git worktree add"), "{guard}");
    assert!(
        guard.contains("github.event.pull_request.base.sha"),
        "{guard}"
    );
    assert!(guard.contains("--manifest-path"), "{guard}");
    assert!(
        guard.contains("static --root \"$GITHUB_WORKSPACE\" --base \"$BASE_SHA\""),
        "{guard}"
    );
    assert!(guard.contains("xtask/Cargo.toml"), "{guard}");
}

#[test]
fn lets_no_content_of_a_pull_request_skip_a_gate() {
    let workflow = read(".github/workflows/ci.yml");
    for filter in [
        "paths:",
        "paths-ignore:",
        "branches-ignore:",
        "continue-on-error",
    ] {
        assert!(!workflow.contains(filter), "ci.yml must not use {filter}");
    }
    assert!(
        !job("gate-guard").contains("cache"),
        "the guard builds the base without a cache of the pull request"
    );
}

#[test]
fn pins_every_action_by_its_full_commit_id() {
    for line in read(".github/workflows/ci.yml").lines() {
        let Some((_, action)) = line.split_once("uses: ") else {
            continue;
        };
        let (_, pin) = action.split_once('@').unwrap_or_else(|| panic!("{line}"));
        let id = pin.split_whitespace().next().unwrap();
        assert!(
            id.len() == 40 && id.chars().all(|c| c.is_ascii_hexdigit()),
            "{line}"
        );
        assert!(
            action.contains(" # "),
            "name the version beside the id: {line}"
        );
    }
}

#[test]
fn clears_the_git_variables_before_the_hook_runs_anything() {
    let hook = read(".githooks/pre-push");
    assert!(hook.starts_with("#!/bin/sh\n"), "{hook}");
    assert!(!hook.contains('\r'), "the hook needs LF line endings");
    let unset = hook
        .find("unset $(git rev-parse --local-env-vars)")
        .expect("unset line");
    let check = hook.find("cargo xtask check --quick").expect("check line");
    assert!(unset < check);
}

#[test]
fn refuses_to_run_the_hook_with_uncommitted_changes_to_tracked_files() {
    let hook = read(".githooks/pre-push");
    assert!(hook.contains("git diff --quiet HEAD"), "{hook}");
}

#[test]
fn keeps_the_hook_executable_in_git() {
    let output = Command::new("git")
        .current_dir(root())
        .args(["ls-files", "--stage", ".githooks/pre-push"])
        .output()
        .unwrap();
    let listing = String::from_utf8(output.stdout).unwrap();
    assert!(listing.starts_with("100755 "), "{listing:?}");
}

#[test]
fn points_claude_at_the_agent_rules() {
    assert_eq!(read("CLAUDE.md").trim(), "@AGENTS.md");
}

#[test]
fn keeps_the_agent_rules_short() {
    let rules = read("AGENTS.md");
    assert!(
        rules.lines().count() <= 60,
        "{} lines",
        rules.lines().count()
    );
    for word in ["test first", "switch a rule off", "cargo xtask check"] {
        assert!(
            rules.to_lowercase().contains(word),
            "AGENTS.md says nothing about {word}"
        );
    }
}

#[test]
fn shows_the_limits_of_limits_rs_on_the_quality_page() {
    let problems = xtask::quality_page::find_page_problems(&read("docs/quality.md"));
    assert!(problems.is_empty(), "{problems:?}");
}
