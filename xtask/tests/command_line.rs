//! The `xtask` program as a user runs it: arguments in, text and exit code out.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use xtask::git::run_git;

const LIB: &str = "crates/a/src/lib.rs";
const FINE: &str = "pub fn fine() {}\n";
const HEAVY: &str = "pub fn heavy(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) {}\n";
const TEN_STATEMENTS: &str = "fn run() {\n    step();\n    step();\n    step();\n    step();\n    step();\n    step();\n    step();\n    step();\n    step();\n    step();\n}\n";

/// A repository with one committed library file and an empty list of old problems.
fn repository(source: &str) -> TempDir {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    run_git(root, &["init", "--quiet"]).unwrap();
    write(root, LIB, source);
    write(root, "quality/baseline.txt", "");
    write(
        root,
        "docs/quality.md",
        &xtask::quality_page::render_limit_table(),
    );
    run_git(root, &["add", "--all"]).unwrap();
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
        "--no-verify",
        "-m",
        "base",
    ]);
    run_git(root, &commit).unwrap();
    folder
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, text).unwrap();
}

/// A report in which the first `covered` lines of the statements ran.
fn write_report(root: &Path, covered: usize) {
    let lines: String = (2..=11)
        .map(|line| format!("DA:{line},{}\n", u64::from(line < covered + 2)))
        .collect();
    let text = format!("SF:{}/{LIB}\n{lines}end_of_record\n", root.display());
    write(root, "target/coverage.lcov", &text);
}

fn xtask(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(arguments)
        .output()
        .unwrap()
}

fn on(root: &TempDir, arguments: &[&str]) -> Output {
    let mut all = arguments.to_vec();
    all.extend(["--root", root.path().to_str().unwrap()]);
    xtask(&all)
}

/// Runs a command inside the repository, with `--root .`.
fn in_folder(folder: &TempDir, arguments: &[&str]) -> Output {
    let mut all = arguments.to_vec();
    all.extend(["--root", "."]);
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(folder.path())
        .args(all)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn prints_the_usage_and_exits_with_two_for_no_command_or_an_unknown_one() {
    for arguments in [&[][..], &["nonsense"][..]] {
        let output = xtask(arguments);
        assert_eq!(output.status.code(), Some(2));
        assert!(text(&output.stderr).contains("usage: cargo xtask"));
    }
}

#[test]
fn measures_a_repository_and_refuses_a_stray_argument() {
    let output = on(&repository(HEAVY), &["measure"]);
    assert!(output.status.success());
    assert!(
        text(&output.stdout).contains("heavy"),
        "{}",
        text(&output.stdout)
    );
    let output = xtask(&["measure", "stray"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("stray"));
}

#[test]
fn passes_and_fails_the_static_checks() {
    let fine = repository(FINE);
    let output = on(&fine, &["static", "--base", "HEAD"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("static checks passed"));
    let heavy = repository(HEAVY);
    let output = on(&heavy, &["static", "--base", "HEAD"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stdout).contains("1 problem\n"),
        "{}",
        text(&output.stdout)
    );
}

#[test]
fn creates_and_shrinks_the_list_of_old_problems() {
    let heavy = repository(HEAVY);
    fs::remove_file(heavy.path().join("quality/baseline.txt")).unwrap();
    let output = on(&heavy, &["baseline", "--create"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let list = fs::read_to_string(heavy.path().join("quality/baseline.txt")).unwrap();
    assert_eq!(list, "parameters\tcrates/a heavy\t6\n");
    let output = on(&heavy, &["baseline"]);
    assert!(text(&output.stdout).contains("nothing"));
}

#[test]
fn judges_a_coverage_report() {
    let folder = repository(TEN_STATEMENTS);
    write_report(folder.path(), 10);
    let report = folder.path().join("target/coverage.lcov");
    let report = report.to_str().unwrap();
    let output = on(&folder, &["coverage", "--report", report, "--base", "HEAD"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("coverage checks passed"));
    write_report(folder.path(), 5);
    let output = on(&folder, &["coverage", "--report", report, "--base", "HEAD"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stdout).contains("1 problem\n"),
        "{}",
        text(&output.stdout)
    );
}

#[test]
fn refuses_a_coverage_command_without_a_report_or_with_a_missing_one() {
    let folder = repository(TEN_STATEMENTS);
    let output = on(&folder, &["coverage", "--base", "HEAD"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("--report"));
    let output = on(
        &folder,
        &["coverage", "--report", "missing.lcov", "--base", "HEAD"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("missing.lcov"));
}

#[test]
fn writes_and_raises_the_coverage_floors() {
    let folder = repository(TEN_STATEMENTS);
    write_report(folder.path(), 6);
    let report = folder.path().join("target/coverage.lcov");
    let report = report.to_str().unwrap();
    let output = on(&folder, &["baseline", "--coverage", report, "--create"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let list = fs::read_to_string(folder.path().join("quality/coverage-baseline.txt")).unwrap();
    assert_eq!(list, format!("coverage\t{LIB}\t60\ncoverage\ttotal\t60\n"));
    write_report(folder.path(), 8);
    let output = on(&folder, &["baseline", "--coverage", report]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let list = fs::read_to_string(folder.path().join("quality/coverage-baseline.txt")).unwrap();
    assert_eq!(list, format!("coverage\t{LIB}\t80\ncoverage\ttotal\t80\n"));
}

#[test]
fn prints_the_problems_of_a_document() {
    let output = xtask(&["docs", "README.md"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
}

#[test]
fn turns_the_hook_on_in_a_repository_that_has_one() {
    let folder = repository(FINE);
    write(folder.path(), ".githooks/pre-push", "#!/bin/sh\n");
    let output = on(&folder, &["hook"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let config = fs::read_to_string(folder.path().join(".git/config")).unwrap();
    assert!(config.contains("hooksPath = .githooks"), "{config}");
}

#[test]
fn refuses_to_turn_the_hook_on_without_a_hooks_folder() {
    let output = on(&repository(FINE), &["hook"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains(".githooks"),
        "{}",
        text(&output.stderr)
    );
}

#[test]
fn stops_the_check_at_the_first_failing_step_and_names_the_hook() {
    let folder = repository(FINE);
    let output = on(&folder, &["check", "--quick"]);
    assert_ne!(output.status.code(), Some(0));
    let message = text(&output.stderr);
    assert!(message.contains("step `format` failed"), "{message}");
    assert!(message.contains("cargo xtask hook"), "{message}");
    assert!(!message.contains("static"), "{message}");
}

#[test]
fn does_not_say_anything_about_the_hook_once_it_is_on() {
    let folder = repository(FINE);
    write(folder.path(), ".githooks/pre-push", "#!/bin/sh\n");
    assert!(on(&folder, &["hook"]).status.success());
    let message = text(&on(&folder, &["check", "--quick"]).stderr);
    assert!(!message.contains("cargo xtask hook"), "{message}");
}

#[test]
fn lists_the_check_and_the_hook_in_the_usage() {
    let message = text(&xtask(&[]).stderr);
    assert!(message.contains("check [--quick]"), "{message}");
    assert!(message.contains("hook"), "{message}");
}

#[test]
fn accepts_the_current_folder_as_the_root_for_every_command() {
    let folder = repository(TEN_STATEMENTS);
    write_report(folder.path(), 10);
    write(folder.path(), "README.md", "A plain sentence.\n");
    write(folder.path(), ".githooks/pre-push", "#!/bin/sh\n");
    let commands: [&[&str]; 7] = [
        &["measure"],
        &["static", "--base", "HEAD"],
        &["baseline"],
        &[
            "coverage",
            "--report",
            "target/coverage.lcov",
            "--base",
            "HEAD",
        ],
        &["baseline", "--coverage", "target/coverage.lcov", "--create"],
        &["docs", "README.md"],
        &["hook"],
    ];
    for arguments in commands {
        let output = in_folder(&folder, arguments);
        assert!(
            output.status.success(),
            "{arguments:?}: {}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
    }
    let output = in_folder(&folder, &["check", "--quick"]);
    assert!(
        text(&output.stderr).contains("step `format` failed"),
        "{}",
        text(&output.stderr)
    );
}
