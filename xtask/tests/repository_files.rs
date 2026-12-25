//! The files that wire the gates into the repository: the workflow, the hook and the rules
//! for people and agents. A job that was emptied or a hook that lost its first lines would
//! look active and do nothing, so these tests read the files themselves.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;
use xtask::git::{git_command, run_git};
use xtask::versions::{find_version_problems, read_workspace_version};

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

/// A deployment reads the version from `Cargo.toml`, and the check has nothing to compare
/// without it.
#[test]
fn has_a_version_and_the_same_one_in_every_place() {
    assert!(read_workspace_version(&root()).is_some());
    assert_eq!(find_version_problems(&root()).unwrap(), [""; 0]);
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
        guard.contains("github.event_name == 'pull_request'"),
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
fn judges_the_coverage_report_with_the_checker_of_the_base_too() {
    let guard = job("gate-guard");
    assert!(
        guard.contains(
            "coverage --root \"$GITHUB_WORKSPACE\" --report \"$REPORT_PATH\" --base \"$BASE_SHA\""
        ),
        "{guard}"
    );
    let download = guard
        .find("actions/download-artifact")
        .expect("download step");
    assert!(
        guard[download..].contains("name: coverage-report"),
        "{guard}"
    );
    let rust = job("rust");
    assert!(
        rust.contains("name: coverage-report"),
        "the artifact has another name"
    );
}

#[test]
fn runs_the_guard_after_the_rust_job_also_when_that_job_failed() {
    let guard = job("gate-guard");
    assert!(guard.contains("needs: rust"), "{guard}");
    assert!(guard.contains("!cancelled()"), "{guard}");
}

#[test]
fn skips_the_guard_with_a_notice_only_when_the_base_has_no_checker() {
    let guard = job("gate-guard");
    assert!(guard.contains("::notice::"), "{guard}");
    assert_eq!(guard.matches("::notice::").count(), 1, "{guard}");
    assert!(
        guard.contains("git cat-file -e \"$BASE_SHA:xtask/Cargo.toml\""),
        "{guard}"
    );
    assert!(
        !guard.contains("git diff"),
        "tool files must not decide: {guard}"
    );
}

#[test]
fn says_what_the_guard_protects_and_what_only_review_protects() {
    let workflow = read(".github/workflows/ci.yml");
    let comment_end = workflow.find("  gate-guard:").expect("guard job");
    let comment = &workflow[..comment_end];
    let comment = &comment[comment.rfind("\n\n").unwrap()..];
    let page = read("docs/quality.md");
    let section =
        &page[page.find("## The guard in CI").unwrap()..page.find("## Known gaps").unwrap()];
    for text in [comment, section] {
        for word in ["coverage", "clippy", "formatting", "review"] {
            assert!(text.contains(word), "{word} is missing in: {text}");
        }
    }
    assert!(section.contains("workflow file"), "{section}");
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

/// A working folder whose hooks are the real `.githooks`, and a bare repository to push to.
fn repository_with_the_hook() -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let work = folder.path().join("work");
    let remote = folder.path().join("remote.git");
    fs::create_dir_all(work.join(".githooks")).unwrap();
    fs::copy(
        root().join(".githooks/pre-push"),
        work.join(".githooks/pre-push"),
    )
    .unwrap();
    fs::write(work.join("file.txt"), "text\n").unwrap();
    run_git(folder.path(), &["init", "--quiet", "--bare", "remote.git"]).unwrap();
    run_git(&work, &["init", "--quiet"]).unwrap();
    run_git(&work, &["config", "core.hooksPath", ".githooks"]).unwrap();
    run_git(&work, &["add", "--all"]).unwrap();
    let identity = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
    ];
    let mut commit = identity.to_vec();
    commit.extend([
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--quiet",
        "-m",
        "first",
    ]);
    run_git(&work, &commit).unwrap();
    run_git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    )
    .unwrap();
    (folder, work)
}

fn push(work: &Path, arguments: &[&str]) -> Output {
    let mut command = git_command(work);
    command.arg("push").args(arguments);
    command.output().unwrap()
}

#[test]
fn does_not_run_the_check_when_a_tag_is_pushed() {
    let (_folder, work) = repository_with_the_hook();
    run_git(&work, &["tag", "v1"]).unwrap();
    let output = push(&work, &["origin", "v1"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn does_not_run_the_check_when_a_branch_is_deleted() {
    let (_folder, work) = repository_with_the_hook();
    let created = push(&work, &["--no-verify", "origin", "HEAD:refs/heads/old"]);
    assert!(created.status.success());
    let output = push(&work, &["origin", ":refs/heads/old"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn runs_the_check_when_a_branch_with_commits_is_pushed() {
    let (_folder, work) = repository_with_the_hook();
    let output = push(&work, &["origin", "HEAD:refs/heads/feature"]);
    assert!(!output.status.success(), "the quick check must run");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("cargo") || message.contains("xtask"),
        "{message}"
    );
}
