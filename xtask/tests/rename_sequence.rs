//! A pull request that renames a listed file: the lists must follow the file, or the next
//! pull request fails in files that its author never touched.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use xtask::git::run_git;

const OLD: &str = "crates/a/src/lib.rs";
const NEW: &str = "crates/a/src/other.rs";
const FUNCTIONS: usize = 501;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, text).unwrap();
}

fn xtask(root: &Path, arguments: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_xtask"));
    command
        .current_dir(root)
        .args(arguments)
        .args(["--root", "."]);
    command.output().unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn commit(root: &Path, message: &str) -> String {
    run_git(root, &["add", "--all"]).unwrap();
    let arguments = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--quiet",
        "--no-verify",
        "-m",
        message,
    ];
    run_git(root, &arguments).unwrap();
    let printed = run_git(root, &["rev-parse", "HEAD"]).unwrap();
    String::from_utf8(printed).unwrap().trim().to_string()
}

/// A report in which 60 % of the lines of `path` ran.
fn write_report(root: &Path, path: &str) {
    let lines: String = (1..=FUNCTIONS)
        .map(|line| format!("DA:{line},{}\n", u64::from(line * 10 <= FUNCTIONS * 6)))
        .collect();
    let report = format!("SF:{}/{path}\n{lines}end_of_record\n", root.display());
    write(root, "target/coverage.lcov", &report);
}

fn assert_passes(root: &Path, base: &str) {
    let output = xtask(root, &["static", "--base", base]);
    assert!(output.status.success(), "static: {}", text(&output));
    let output = xtask(
        root,
        &[
            "coverage",
            "--report",
            "target/coverage.lcov",
            "--base",
            base,
        ],
    );
    assert!(output.status.success(), "coverage: {}", text(&output));
}

#[test]
fn keeps_both_lists_in_step_with_a_renamed_file() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    run_git(root, &["init", "--quiet"]).unwrap();
    let source: String = (0..FUNCTIONS)
        .map(|n| format!("pub fn f{n}() {{}}\n"))
        .collect();
    write(root, OLD, &source);
    write(
        root,
        "quality/baseline.txt",
        &format!("file-lines\t{OLD}\t{FUNCTIONS}\n"),
    );
    write(
        root,
        "quality/coverage-baseline.txt",
        &format!("coverage\t{OLD}\t50\n"),
    );
    write(
        root,
        "docs/quality.md",
        &xtask::quality_page::render_limit_table(),
    );
    write_report(root, OLD);
    let base = commit(root, "base");
    assert_passes(root, &base);

    run_git(root, &["mv", OLD, NEW]).unwrap();
    write_report(root, NEW);
    let output = xtask(root, &["static", "--base", &base]);
    let message = text(&output);
    assert_eq!(output.status.code(), Some(1), "{message}");
    assert!(message.contains("2 problems"), "{message}");
    assert!(message.contains("quality/baseline.txt"), "{message}");
    assert!(
        message.contains("quality/coverage-baseline.txt"),
        "{message}"
    );
    assert!(message.contains(OLD), "{message}");
    assert!(message.contains("cargo xtask baseline"), "{message}");

    let output = xtask(root, &["baseline", "--base", &base]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("2 paths renamed"),
        "{}",
        text(&output)
    );
    assert!(
        !text(&output).contains("0 entries removed"),
        "{}",
        text(&output)
    );
    let baseline = fs::read_to_string(root.join("quality/baseline.txt")).unwrap();
    assert_eq!(baseline, format!("file-lines\t{NEW}\t{FUNCTIONS}\n"));
    let floors = fs::read_to_string(root.join("quality/coverage-baseline.txt")).unwrap();
    assert_eq!(floors, format!("coverage\t{NEW}\t50\n"));
    assert_passes(root, &base);

    let renamed = commit(root, "rename");
    assert_passes(root, &renamed);
}
