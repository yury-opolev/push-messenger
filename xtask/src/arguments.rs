//! The options of a command.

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
    /// `--create`: write the list for the first time.
    pub create: bool,
}

/// Reads `arguments`. Only the options named in `allowed` (`--root`, `--base`, `--create`)
/// are accepted, each at most once.
pub fn read_options(arguments: &[String], allowed: &[&str]) -> Result<Options> {
    let mut options = Options::default();
    let mut remaining = arguments.iter();
    while let Some(argument) = remaining.next() {
        if !allowed.contains(&argument.as_str()) {
            bail!("unexpected argument `{argument}`");
        }
        match argument.as_str() {
            "--root" => {
                let folder = PathBuf::from(take_value(&mut remaining, argument)?);
                set_once(&mut options.root, folder, argument)?;
            }
            "--base" => {
                let commit = take_value(&mut remaining, argument)?;
                set_once(&mut options.base, commit, argument)?;
            }
            _ => {
                let is_first = !options.create;
                options.create = true;
                if !is_first {
                    bail!("`{argument}` is given twice");
                }
            }
        }
    }
    Ok(options)
}

fn take_value(remaining: &mut Iter<'_, String>, name: &str) -> Result<String> {
    match remaining.next() {
        Some(value) if !value.starts_with("--") => Ok(value.clone()),
        _ => bail!("`{name}` needs a value"),
    }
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

    const ALL: [&str; 3] = ["--root", "--base", "--create"];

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
}
