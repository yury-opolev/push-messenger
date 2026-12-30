//! `attach --server <url>`.

use std::ffi::OsString;
use std::path::PathBuf;

use super::{Cli, Command, unknown_option};

/// Parses what comes after the word `attach`.
pub(super) fn parse(
    mut args: impl Iterator<Item = OsString>,
    default_dir: impl FnOnce() -> PathBuf,
) -> Result<Cli, String> {
    let (mut dir, mut server) = (None, None);
    while let Some(arg) = args.next() {
        let option = arg.to_string_lossy().into_owned();
        let slot = match option.as_str() {
            "--dir" => &mut dir,
            "--server" => &mut server,
            _ if option.starts_with('-') => return Err(unknown_option(&option)),
            _ => return Err("unexpected argument".to_owned()),
        };
        let value = args.next().filter(|value| !value.is_empty());
        let value = value.ok_or_else(|| format!("{option} needs a value"))?;
        if slot.replace(value).is_some() {
            return Err(format!("{option} is given twice"));
        }
    }
    let server = server.ok_or("attach needs --server <url>")?;
    Ok(Cli {
        dir: dir.map_or_else(default_dir, PathBuf::from),
        command: Command::Attach {
            server: server.to_string_lossy().into_owned(),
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
