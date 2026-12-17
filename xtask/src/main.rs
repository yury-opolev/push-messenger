use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Result, bail};
use xtask::arguments::{Options, PATHS, read_options};
use xtask::baseline_command::run_baseline;
use xtask::check_command::run_check_command;
use xtask::coverage_command::{run_coverage, run_coverage_baseline};
use xtask::documents::explain_documents;
use xtask::hook::install_hook;
use xtask::measure::measure_repository;
use xtask::static_checks::run_static;

const USAGE: &str = "usage: cargo xtask <command>

commands:
    measure [--root <folder>]               print every function and file over a limit
    static [--root <folder>] [--base <commit>]
                                            check the code against the list of old problems
    baseline [--base <commit>] [--root <folder>]
                                            lower the numbers of the list and remove old entries
    baseline --create [--root <folder>]     write the list for the first time
    baseline --coverage <lcov>... [--create] [--base <commit>] [--root <folder>]
                                            raise the coverage floors from the lowest of the reports,
                                            or write them for the first time
    coverage --report <lcov> [--base <commit>] [--root <folder>]
                                            judge a coverage report: every file and the changed lines
    docs [<path>...] [--root <folder>]      print every problem of the documents, also the old ones
    check [--quick] [--base <commit>] [--root <folder>]
                                            run every gate; --quick is the format check and the static checks
    hook [--root <folder>]                  turn on the pre-push hook of this repository";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match run(&arguments) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[String]) -> Result<ExitCode> {
    let Some((command, rest)) = arguments.split_first() else {
        return Ok(print_usage());
    };
    match command.as_str() {
        "measure" => run_measure(rest),
        "static" => run_static_command(rest),
        "baseline" => run_baseline_command(rest),
        "coverage" => run_coverage_command(rest),
        "docs" => run_docs_command(rest),
        "check" => run_check_arguments(rest),
        "hook" => run_hook_command(rest),
        _ => Ok(print_usage()),
    }
}

fn print_usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn run_measure(arguments: &[String]) -> Result<ExitCode> {
    let options = read_options(arguments, &["--root"])?;
    for line in measure_repository(&root_of(&options))? {
        println!("{line}");
    }
    Ok(ExitCode::SUCCESS)
}

fn run_static_command(arguments: &[String]) -> Result<ExitCode> {
    let options = read_options(arguments, &["--root", "--base"])?;
    let problems = run_static(&root_of(&options), options.base.as_deref())?;
    Ok(print_problems(&problems, "static checks passed"))
}

fn run_coverage_command(arguments: &[String]) -> Result<ExitCode> {
    let options = read_options(arguments, &["--root", "--report", "--base"])?;
    let Some(report) = options.report.as_deref() else {
        bail!("`coverage` needs `--report <lcov>`\n\n{USAGE}");
    };
    let problems = run_coverage(
        &root_of(&options),
        Path::new(report),
        options.base.as_deref(),
    )?;
    Ok(print_problems(&problems, "coverage checks passed"))
}

/// `1 problem`, `2 problems`.
fn count_problems(count: usize) -> String {
    if count == 1 {
        "1 problem".to_string()
    } else {
        format!("{count} problems")
    }
}

fn print_problems(problems: &[String], success: &str) -> ExitCode {
    if problems.is_empty() {
        println!("{success}");
        return ExitCode::SUCCESS;
    }
    for problem in problems {
        println!("{problem}");
    }
    println!("{}", count_problems(problems.len()));
    ExitCode::FAILURE
}

fn run_baseline_command(arguments: &[String]) -> Result<ExitCode> {
    let options = read_options(arguments, &["--root", "--base", "--create", "--coverage"])?;
    let root = root_of(&options);
    let line = if options.coverage_reports.is_empty() {
        run_baseline(&root, options.create, options.base.as_deref())?
    } else {
        run_coverage_baseline(
            &root,
            &options.coverage_reports,
            options.create,
            options.base.as_deref(),
        )?
    };
    println!("{line}");
    Ok(ExitCode::SUCCESS)
}

fn run_check_arguments(arguments: &[String]) -> Result<ExitCode> {
    let options = read_options(arguments, &["--root", "--base", "--quick"])?;
    Ok(run_check_command(&root_of(&options), &options))
}

fn run_hook_command(arguments: &[String]) -> Result<ExitCode> {
    let options = read_options(arguments, &["--root"])?;
    install_hook(&root_of(&options))?;
    println!("the pre-push hook is on; git runs .githooks/pre-push before a push");
    Ok(ExitCode::SUCCESS)
}

fn run_docs_command(arguments: &[String]) -> Result<ExitCode> {
    let options = read_options(arguments, &["--root", PATHS])?;
    for line in explain_documents(&root_of(&options), &options.paths)? {
        println!("{line}");
    }
    Ok(ExitCode::SUCCESS)
}

/// The folder of `--root`, as an absolute path: the coverage report names its files by
/// absolute paths, and `.` would match none of them.
fn root_of(options: &Options) -> PathBuf {
    let root = options.root.clone().unwrap_or_else(workspace_root);
    std::path::absolute(&root).unwrap_or(root)
}

/// The folder that holds `xtask`: the root of the workspace.
fn workspace_root() -> PathBuf {
    let manifest_folder = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_folder
        .parent()
        .unwrap_or(manifest_folder)
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_one_problem_in_the_singular() {
        assert_eq!(count_problems(1), "1 problem");
        assert_eq!(count_problems(2), "2 problems");
        assert_eq!(count_problems(0), "0 problems");
    }
}
