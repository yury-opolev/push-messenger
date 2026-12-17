//! The options of a command.

use std::iter::Peekable;
use std::path::PathBuf;
use std::slice::Iter;

use anyhow::{Result, bail};

/// What the command line asked for besides the command itself.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `--root <folder>`: the repository to check. The default is this workspace.
    pub root: Option<PathBuf>,
    /// `--base <commit>`: what the list of old problems is compared with.
    pub base: Option<String>,
    /// `--report <lcov>`: the coverage report to judge.
    pub report: Option<String>,
    /// `--coverage <lcov>...`: the coverage reports to take the floors from.
    pub coverage_reports: Vec<String>,
    /// `--create`: write the list for the first time.
    pub create: bool,
    /// `--quick`: only the checks that take seconds.
    pub is_quick: bool,
    /// Paths without an option name, for the commands that take them.
    pub paths: Vec<String>,
}

/// The word in `allowed` for a command that takes paths.
pub const PATHS: &str = "<path>";

/// Reads `arguments`. Only the options named in `allowed` (`--root`, `--base`, `--report`,
/// `--coverage`, `--create`, `--quick`) are accepted, each at most once. Paths without an
/// option name are accepted when `allowed` has `PATHS`.
pub fn read_options(arguments: &[String], allowed: &[&str]) -> Result<Options> {
    let mut options = Options::default();
    let mut remaining = arguments.iter().peekable();
    while let Some(argument) = remaining.next() {
        if allowed.contains(&PATHS) && !argument.starts_with("--") {
            options.paths.push(argument.clone());
            continue;
        }
        if !allowed.contains(&argument.as_str()) {
            bail!("unexpected argument `{argument}`");
        }
        read_option(&mut options, argument, &mut remaining)?;
    }
    Ok(options)
}

fn read_option(
    options: &mut Options,
    argument: &str,
    remaining: &mut Peekable<Iter<'_, String>>,
) -> Result<()> {
    match argument {
        "--root" => {
            let folder = PathBuf::from(take_value(remaining, argument)?);
            set_once(&mut options.root, folder, argument)
        }
        "--base" => set_once(
            &mut options.base,
            take_value(remaining, argument)?,
            argument,
        ),
        "--report" => set_once(
            &mut options.report,
            take_value(remaining, argument)?,
            argument,
        ),
        "--coverage" => {
            if !options.coverage_reports.is_empty() {
                bail!("`{argument}` is given twice");
            }
            options
                .coverage_reports
                .push(take_value(remaining, argument)?);
            while let Some(value) = remaining.next_if(|value| !value.starts_with("--")) {
                options.coverage_reports.push(value.clone());
            }
            Ok(())
        }
        "--quick" => set_flag(&mut options.is_quick, argument),
        _ => set_flag(&mut options.create, argument),
    }
}

fn take_value(remaining: &mut Peekable<Iter<'_, String>>, name: &str) -> Result<String> {
    match remaining.next() {
        Some(value) if !value.starts_with("--") => Ok(value.clone()),
        _ => bail!("`{name}` needs a value"),
    }
}

fn set_flag(flag: &mut bool, name: &str) -> Result<()> {
    if *flag {
        bail!("`{name}` is given twice");
    }
    *flag = true;
    Ok(())
}

fn set_once<T>(slot: &mut Option<T>, value: T, name: &str) -> Result<()> {
    if slot.is_some() {
        bail!("`{name}` is given twice");
    }
    *slot = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(arguments: &[&str], allowed: &[&str]) -> Result<Options> {
        let arguments: Vec<String> = arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect();
        read_options(&arguments, allowed)
    }

    fn message(arguments: &[&str], allowed: &[&str]) -> String {
        format!("{:#}", read(arguments, allowed).unwrap_err())
    }

    const ALL: [&str; 5] = ["--root", "--base", "--create", "--report", "--coverage"];

    #[test]
    fn reads_no_options() {
        assert_eq!(read(&[], &ALL).unwrap(), Options::default());
    }

    #[test]
    fn reads_every_option() {
        let options = read(
            &["--root", "some/folder", "--base", "abc123", "--create"],
            &ALL,
        )
        .unwrap();
        assert_eq!(options.root, Some(PathBuf::from("some/folder")));
        assert_eq!(options.base.as_deref(), Some("abc123"));
        assert!(options.create);
    }

    #[test]
    fn reads_paths_only_for_a_command_that_takes_them() {
        let options = read(&["a.md", "--root", "r", "b.md"], &["--root", PATHS]).unwrap();
        assert_eq!(options.paths, ["a.md", "b.md"]);
        assert_eq!(options.root, Some(PathBuf::from("r")));
        assert!(message(&["a.md"], &["--root"]).contains("a.md"));
        assert!(message(&["--other"], &["--root", PATHS]).contains("--other"));
    }

    #[test]
    fn reads_the_quick_option_once() {
        assert!(read(&["--quick"], &["--quick"]).unwrap().is_quick);
        assert!(!read(&[], &["--quick"]).unwrap().is_quick);
        assert!(message(&["--quick", "--quick"], &["--quick"]).contains("twice"));
        assert!(message(&["--quick"], &["--root"]).contains("--quick"));
    }

    #[test]
    fn refuses_an_option_the_command_does_not_take() {
        assert!(message(&["--create"], &["--root"]).contains("--create"));
        assert!(message(&["--other"], &ALL).contains("--other"));
        assert!(message(&["stray"], &ALL).contains("stray"));
    }

    #[test]
    fn refuses_an_option_without_its_value() {
        assert!(message(&["--base"], &ALL).contains("--base"));
        assert!(message(&["--root", "--create"], &ALL).contains("--root"));
    }

    #[test]
    fn refuses_an_option_that_is_given_twice() {
        assert!(message(&["--base", "a", "--base", "b"], &ALL).contains("twice"));
        assert!(message(&["--create", "--create"], &ALL).contains("twice"));
    }

    #[test]
    fn reads_a_report_and_several_coverage_reports() {
        let options = read(
            &[
                "--report",
                "a.lcov",
                "--coverage",
                "b.lcov",
                "c.lcov",
                "--create",
            ],
            &ALL,
        )
        .unwrap();
        assert_eq!(options.report.as_deref(), Some("a.lcov"));
        assert_eq!(options.coverage_reports, ["b.lcov", "c.lcov"]);
        assert!(options.create);
    }

    #[test]
    fn refuses_a_report_option_without_a_value_or_given_twice() {
        assert!(message(&["--report"], &ALL).contains("--report"));
        assert!(message(&["--coverage"], &ALL).contains("--coverage"));
        assert!(message(&["--coverage", "--create"], &ALL).contains("--coverage"));
        assert!(message(&["--report", "a", "--report", "b"], &ALL).contains("twice"));
        assert!(message(&["--coverage", "a", "--coverage", "b"], &ALL).contains("twice"));
    }
}
