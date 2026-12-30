//! `computer connect|status|disconnect` and their options.

use std::ffi::OsString;
use std::path::PathBuf;

use super::{Cli, Command, JsonCommand, unknown_option};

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
    Disconnect,
}

/// `computer <action> --server <url>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerCommand {
    pub action: ComputerAction,
    pub server: String,
}

#[derive(Default)]
struct Options {
    dir: Option<String>,
    server: Option<String>,
    name: Option<String>,
    code: Option<String>,
}

impl Options {
    fn slot(&mut self, option: &str) -> Option<&mut Option<String>> {
        match option {
            "--dir" => Some(&mut self.dir),
            "--server" => Some(&mut self.server),
            "--name" => Some(&mut self.name),
            "--code" => Some(&mut self.code),
            _ => None,
        }
    }
}

/// Parses what comes after the word `computer`. The text of an argument is not shown in an
/// error: it may be the code.
pub(super) fn parse(
    mut args: impl Iterator<Item = OsString>,
    default_dir: impl FnOnce() -> PathBuf,
) -> Result<Cli, String> {
    let mut options = Options::default();
    let mut words = Vec::new();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        if !text.starts_with('-') {
            words.push(text);
            continue;
        }
        let (option, inline) = match text.split_once('=') {
            Some((option, value)) => (option, Some(value.to_owned())),
            None => (text.as_str(), None),
        };
        let slot = options.slot(option).ok_or_else(|| unknown_option(option))?;
        let value = inline.or_else(|| args.next().map(|next| next.to_string_lossy().into_owned()));
        let value = value.map(|value| value.trim().to_owned());
        let value = value.filter(|value| !value.is_empty());
        let value = value.ok_or_else(|| format!("{option} needs a value"))?;
        if slot.replace(value).is_some() {
            return Err(format!("{option} is given twice"));
        }
    }
    let action = action(&words, &mut options)?;
    if options.name.is_some() || options.code.is_some() {
        return Err("--name and --code belong to computer connect".to_owned());
    }
    let server = options.server.ok_or("computer needs --server <url>")?;
    Ok(Cli {
        dir: options.dir.map_or_else(default_dir, PathBuf::from),
        command: Command::Json(JsonCommand::Computer(ComputerCommand { action, server })),
    })
}

fn action(words: &[String], options: &mut Options) -> Result<ComputerAction, String> {
    match words {
        [word] if word == "connect" => Ok(ComputerAction::Connect {
            name: options.name.take(),
            with_code: match options.code.take().as_deref() {
                None => false,
                Some("-") => true,
                // Other programs can read the arguments of a program that runs.
                Some(_) => return Err("computer connect takes a code only as --code -".to_owned()),
            },
        }),
        [word] if word == "status" => Ok(ComputerAction::Status),
        [word] if word == "disconnect" => Ok(ComputerAction::Disconnect),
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
            ComputerAction::Disconnect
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
                &["status", "--code", "-"],
                "--name and --code belong to computer connect",
            ),
        ] {
            assert_eq!(parsed(args).unwrap_err(), reason, "{args:?}");
        }
    }
}
