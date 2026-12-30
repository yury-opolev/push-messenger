//! `computer connect|status|disconnect` and their options.

use std::ffi::OsString;
use std::path::PathBuf;

use super::options::{Known, Options};
use super::{Cli, Command, JsonCommand};

/// What to do with this computer's connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputerAction {
    Connect {
        /// The name that the owner sees; the computer's own name when there is none.
        name: Option<String>,
        /// A typed code comes on standard input: no browser.
        with_code: bool,
    },
    Status,
    Disconnect {
        /// The key goes too.
        with_key: bool,
    },
}

/// `computer <action> --server <url>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerCommand {
    pub action: ComputerAction,
    pub server: String,
}

const OPTIONS: [Known; 5] = [
    ("--dir", "a folder"),
    ("--server", "a value"),
    ("--name", "a value"),
    ("--code", "a value"),
    ("--delete-key", ""),
];

/// Parses what comes after the word `computer`.
pub(super) fn parse(
    args: impl Iterator<Item = OsString>,
    default_dir: impl FnOnce() -> PathBuf,
) -> Result<Cli, String> {
    let mut options = Options::read(args, &OPTIONS)?;
    let action = action(&mut options)?;
    if options.has("--name") || options.has("--code") {
        return Err("--name and --code belong to computer connect".to_owned());
    }
    if options.has("--delete-key") {
        return Err("--delete-key belongs to computer disconnect".to_owned());
    }
    let server = options.take_text("--server");
    let server = server.ok_or("computer needs --server <url>")?;
    Ok(Cli {
        dir: options
            .take("--dir")
            .map_or_else(default_dir, PathBuf::from),
        command: Command::Json(JsonCommand::Computer(ComputerCommand { action, server })),
    })
}

fn action(options: &mut Options) -> Result<ComputerAction, String> {
    match options.words.join(" ").as_str() {
        "connect" => Ok(ComputerAction::Connect {
            name: options.take_text("--name"),
            with_code: match options.take_text("--code").as_deref() {
                None => false,
                Some("-") => true,
                // Other programs can read the arguments of a program that runs.
                Some(_) => return Err("computer connect takes a code only as --code -".to_owned()),
            },
        }),
        "status" => Ok(ComputerAction::Status),
        "disconnect" => Ok(ComputerAction::Disconnect {
            with_key: options.take("--delete-key").is_some(),
        }),
        _ => Err("computer needs one of connect, status and disconnect".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "https://chat.example.com";

    fn parsed(args: &[&str]) -> Result<Cli, String> {
        let args = std::iter::once("computer").chain(args.iter().copied());
        crate::cli::parse(args.map(OsString::from), || PathBuf::from("default-dir"))
    }

    fn action_of(args: &[&str]) -> ComputerAction {
        let cli = parsed(args).unwrap();
        let Command::Json(JsonCommand::Computer(command)) = cli.command else {
            panic!("another command");
        };
        assert_eq!(command.server, SERVER);
        command.action
    }

    #[test]
    fn the_three_actions_parse() {
        let connect = |name: Option<&str>, with_code| ComputerAction::Connect {
            name: name.map(str::to_owned),
            with_code,
        };
        assert_eq!(
            action_of(&["connect", "--server", SERVER]),
            connect(None, false)
        );
        assert_eq!(
            action_of(&[
                "connect",
                "--name=My desk",
                "--code",
                "-",
                "--server",
                SERVER
            ]),
            connect(Some("My desk"), true)
        );
        assert_eq!(
            action_of(&["status", "--server", SERVER]),
            ComputerAction::Status
        );
        assert_eq!(
            action_of(&["--server", SERVER, "disconnect"]),
            ComputerAction::Disconnect { with_key: false }
        );
        assert_eq!(
            action_of(&["disconnect", "--delete-key", "--server", SERVER]),
            ComputerAction::Disconnect { with_key: true }
        );
        let elsewhere = parsed(&["status", "--server", SERVER, "--dir", "other"]).unwrap();
        assert_eq!(elsewhere.dir, PathBuf::from("other"));
        assert_eq!(
            parsed(&["status", "--server", SERVER]).unwrap().dir,
            PathBuf::from("default-dir")
        );
    }

    #[test]
    fn mistakes_are_refused_and_never_show_a_code() {
        for (args, reason) in [
            (
                &[][..],
                "computer needs one of connect, status and disconnect",
            ),
            (
                &["SECRET"],
                "computer needs one of connect, status and disconnect",
            ),
            (
                &["connect", "SECRET"],
                "computer needs one of connect, status and disconnect",
            ),
            (&["connect"], "computer needs --server <url>"),
            (&["connect", "--server"], "--server needs a value"),
            (&["connect", "--server", " "], "--server needs a value"),
            (
                &["connect", "--name", "a", "--name", "b"],
                "--name is given twice",
            ),
            (&["connect", "-SECRET"], "unknown option"),
            (
                &["connect", "--code", "SECRET"],
                "computer connect takes a code only as --code -",
            ),
            (
                &["status", "--delete-key"],
                "--delete-key belongs to computer disconnect",
            ),
            (
                &["disconnect", "--delete-key=yes"],
                "--delete-key takes no value",
            ),
            (
                &["status", "--code", "-"],
                "--name and --code belong to computer connect",
            ),
        ] {
            assert_eq!(parsed(args).unwrap_err(), reason, "{args:?}");
        }
    }
}
