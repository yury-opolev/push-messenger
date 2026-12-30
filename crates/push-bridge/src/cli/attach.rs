//! `attach --server <url>`.

use std::ffi::OsString;
use std::path::PathBuf;

use super::options::{Known, Options};
use super::{Cli, Command};

const OPTIONS: [Known; 2] = [("--dir", "a folder"), ("--server", "a value")];

/// Parses what comes after the word `attach`.
pub(super) fn parse(
    args: impl Iterator<Item = OsString>,
    default_dir: impl FnOnce() -> PathBuf,
) -> Result<Cli, String> {
    let mut options = Options::read(args, &OPTIONS)?;
    if !options.words.is_empty() {
        return Err("unexpected argument".to_owned());
    }
    let server = options.take_text("--server");
    Ok(Cli {
        dir: options
            .take("--dir")
            .map_or_else(default_dir, PathBuf::from),
        command: Command::Attach {
            server: server.ok_or("attach needs --server <url>")?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::USAGE;

    fn parsed(args: &[&str]) -> Result<Cli, String> {
        let args = std::iter::once("attach").chain(args.iter().copied());
        crate::cli::parse(args.map(OsString::from), || PathBuf::from("default-dir"))
    }

    #[test]
    fn it_takes_the_server_and_is_not_in_the_help() {
        let server = "https://chat.example.com";
        let command = Command::Attach {
            server: server.to_owned(),
        };
        let cli = parsed(&["--server", server]).unwrap();
        assert_eq!((cli.dir, cli.command), ("default-dir".into(), command));
        let cli = parsed(&["--dir", "other", "--server", server]).unwrap();
        assert_eq!(cli.dir, PathBuf::from("other"));
        for first in [&["--dir", "other"][..], &["--dir=other"]] {
            let args = [first, &["attach", "--server", server]].concat();
            let args = args.into_iter().map(OsString::from);
            let before = crate::cli::parse(args, || PathBuf::from("default-dir")).unwrap();
            assert_eq!(before, cli);
        }
        assert!(!USAGE.contains("attach"));
    }

    #[test]
    fn mistakes_are_refused() {
        for (args, reason) in [
            (&[][..], "attach needs --server <url>"),
            (&["--server"], "--server needs a value"),
            (
                &["--server", "a", "--server", "b"],
                "--server is given twice",
            ),
            (&["--code", "x"], "unknown option --code"),
            (&["more"], "unexpected argument"),
        ] {
            assert_eq!(parsed(args).unwrap_err(), reason);
        }
    }
}
