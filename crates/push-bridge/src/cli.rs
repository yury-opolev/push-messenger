//! The command line: `push-agent-bridge [--dir <folder>] <command>`.

mod attach;
mod computer;
mod options;

use std::ffi::OsString;
use std::path::PathBuf;

use push_bridge::enroll_code::{CodeSource, code_source};

pub use computer::{ComputerAction, ComputerCommand};
use options::Options;

pub const USAGE: &str = "\
usage: push-agent-bridge [--dir <folder>] <command>

commands:
  keygen                 create the key if needed; print its storage and thumbprint
  thumbprint             print the thumbprint of the existing key
  enroll [--code <code> | --code -]
                         enroll with the owner's one-time code and register this device;
                         the code comes from --code <code>, from standard input with
                         --code -, or from PUSH_AGENT_ENROLL_CODE
  setup                  set a new agent up from one JSON object on standard input
                         (server, code, name, backend, work_folder, coda): write
                         config.json, make the key and enroll; print one line of JSON
  set-mode               change how Coda asks before it uses a tool, from one JSON object
                         on standard input (default_permission_mode,
                         own_agents_in_bypass); print one line of JSON
  set-own-agent-tools    choose who decides about Claude's tools for messages of your own
                         agents, from one JSON object on standard input
                         (own_agent_tools: ask or session); print one line of JSON
  computer connect --server <url> [--name <text>] [--code -]
                         connect this computer to your account, once: agree in the
                         browser, or give a code on standard input with --code -;
                         print one line of JSON
  computer status --server <url>
  computer disconnect --server <url> [--delete-key]
                         say if this computer is connected, or disconnect it (and
                         delete its key); print one line of JSON
  run                    run the bridge (what the scheduled task runs)
  status                 print the configuration path, the key, the device, the folder
                         and the sessions (no secrets)
  pause [--reason <text>] [--drain-timeout <seconds>]
                         ask the running bridge to pause Coda for an upgrade: Coda
                         finishes its work (600 seconds at most by default), saves its
                         state and is stopped; it starts again with its state once its
                         program changed (or on resume)
  resume                 ask the running bridge to start Coda again now (or to cancel a
                         pause that is still draining)
  help                   print this help

--dir names the bridge's folder (config.json, state.json, logs); by default
%LOCALAPPDATA%\\push-messenger\\coda-bridge on Windows.

exit codes: 0 done; 1 failed; 2 not set up (no key, not enrolled, or the key is not
accepted: enroll again); 3 the key provider failed.";

/// What to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Keygen,
    Thumbprint,
    Enroll {
        code: CodeSource,
    },
    /// Takes one JSON object on standard input.
    Json(JsonCommand),
    Run,
    Status,
    /// Pauses the running bridge's backend for an upgrade.
    Pause {
        reason: Option<String>,
        /// How long the backend may finish its work, in seconds.
        drain_timeout: Option<u64>,
    },
    /// Starts the running bridge's paused backend again.
    Resume,
    /// Serves the bridge's tools to Coda over stdio (MCP); Coda starts it, people do not,
    /// so the help does not list it.
    ToolsMcp,
    /// Connects the Claude Code session that starts it; people do not start it either.
    ClaudeChannel,
    /// Serves the session of the program that starts it; people do not start it either.
    Attach {
        server: String,
    },
    /// OAuth connection adapter; contains no provider credentials.
    Connect {
        name: String,
    },
    Help,
}

/// The commands that print one line of JSON. All but `computer` take one JSON object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonCommand {
    /// Sets a new agent up.
    Setup,
    /// Changes the default mode.
    SetMode,
    /// Changes who decides about Claude's tools for the owner's own agents.
    SetOwnAgentTools,
    /// This computer's connection to a person.
    Computer(ComputerCommand),
}

/// A parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    /// The bridge's folder.
    pub dir: PathBuf,
    pub command: Command,
}

/// The command that a lone word names; the options that belong to it are taken from
/// the caller's, so that a leftover option can be refused.
fn command_named(word: &str, options: &mut Options) -> Result<Command, String> {
    Ok(match word {
        "enroll" => Command::Enroll {
            code: code_source(options.take_text("--code")),
        },
        "pause" => Command::Pause {
            reason: options.take_text("--reason"),
            drain_timeout: drain_timeout(options)?,
        },
        _ => return json_command(word).map_or_else(|| plain_command(word), Ok),
    })
}

/// The command that a word names, when it takes one JSON object.
fn json_command(word: &str) -> Option<Command> {
    let command = match word {
        "setup" => JsonCommand::Setup,
        "set-mode" => JsonCommand::SetMode,
        "set-own-agent-tools" => JsonCommand::SetOwnAgentTools,
        _ => return None,
    };
    Some(Command::Json(command))
}

/// The command without options that a word names.
fn plain_command(word: &str) -> Result<Command, String> {
    Ok(match word {
        "keygen" => Command::Keygen,
        "thumbprint" => Command::Thumbprint,
        "run" => Command::Run,
        "status" => Command::Status,
        "resume" => Command::Resume,
        "tools-mcp" => Command::ToolsMcp,
        "claude-channel" => Command::ClaudeChannel,
        "help" => Command::Help,
        // The word is not shown: it may be the code, given without its option.
        _ => return Err("unknown command".to_owned()),
    })
}

/// Parses the arguments after the program's name. `computer` and `attach` have options of
/// their own.
pub fn parse(
    args: impl IntoIterator<Item = OsString>,
    default_dir: impl FnOnce() -> PathBuf,
) -> Result<Cli, String> {
    let mut args: Vec<OsString> = args.into_iter().collect();
    // `--dir` may stand before the command.
    let place = match args.first().and_then(|first| first.to_str()) {
        Some("--dir") => 2,
        Some(first) if first.starts_with("--dir=") => 1,
        _ => 0,
    };
    let command = args.get(place).and_then(|word| word.to_str());
    let parse = match command {
        Some("computer") => computer::parse,
        Some("attach") => attach::parse,
        _ => return parse_bridge(args.into_iter(), default_dir),
    };
    args.remove(place);
    parse(args.into_iter(), default_dir)
}

const OPTIONS: [options::Known; 4] = [
    ("--dir", "a folder"),
    ("--code", "the enrollment code"),
    ("--reason", "a text"),
    ("--drain-timeout", "seconds"),
];

/// The commands of the bridge. The options may come anywhere; `--dir` defaults to
/// `default_dir()`.
fn parse_bridge(
    args: impl Iterator<Item = OsString>,
    default_dir: impl FnOnce() -> PathBuf,
) -> Result<Cli, String> {
    let mut options = Options::read(args, &OPTIONS)?;
    let dir = options.take("--dir").map(PathBuf::from);
    let words = std::mem::take(&mut options.words);
    let command = match words.as_slice() {
        [command, name] if command == "connect" && push_mcp_connections::valid_name(name) => {
            Command::Connect { name: name.clone() }
        }
        [] => return Err("no command given".to_owned()),
        [word] => command_named(word, &mut options)?,
        [_, _, ..] => return Err("unexpected argument".to_owned()),
    };
    for (option, owner) in [
        ("--code", "enroll"),
        ("--reason", "pause"),
        ("--drain-timeout", "pause"),
    ] {
        if options.has(option) {
            return Err(format!("{option} belongs to {owner}"));
        }
    }
    Ok(Cli {
        dir: dir.unwrap_or_else(default_dir),
        command,
    })
}

/// `--drain-timeout`, in seconds.
fn drain_timeout(options: &mut Options) -> Result<Option<u64>, String> {
    let Some(value) = options.take_text("--drain-timeout") else {
        return Ok(None);
    };
    let seconds = value.parse::<u64>();
    let seconds = seconds.map_err(|_| "--drain-timeout needs a whole number of seconds")?;
    Ok(Some(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Cli, String> {
        parse(args.iter().map(OsString::from), || {
            PathBuf::from("default-dir")
        })
    }

    fn command(args: &[&str]) -> Command {
        parsed(args).unwrap().command
    }

    #[test]
    fn commands_parse() {
        assert_eq!(command(&["keygen"]), Command::Keygen);
        assert_eq!(command(&["thumbprint"]), Command::Thumbprint);
        for (word, json) in [
            ("setup", JsonCommand::Setup),
            ("set-mode", JsonCommand::SetMode),
            ("set-own-agent-tools", JsonCommand::SetOwnAgentTools),
        ] {
            assert_eq!(command(&[word]), Command::Json(json));
        }
        assert_eq!(command(&["run"]), Command::Run);
        assert_eq!(command(&["status"]), Command::Status);
        for help in ["help", "--help", "-h"] {
            assert_eq!(command(&[help]), Command::Help);
        }
        let enroll = Command::Enroll {
            code: CodeSource::Argument("ABCD-1234".into()),
        };
        assert_eq!(command(&["enroll", "--code", "ABCD-1234"]), enroll);
        assert_eq!(command(&["--code=ABCD-1234", "enroll"]), enroll);
        assert_eq!(command(&["enroll", "--code", " ABCD-1234 "]), enroll);
    }

    #[test]
    fn enroll_takes_its_code_from_standard_input_or_the_environment() {
        let source = |code: CodeSource| Command::Enroll { code };
        assert_eq!(
            command(&["enroll", "--code", "-"]),
            source(CodeSource::StandardInput)
        );
        assert_eq!(
            command(&["enroll", "--code=-"]),
            source(CodeSource::StandardInput)
        );
        assert_eq!(command(&["enroll"]), source(CodeSource::Environment));
    }

    #[test]
    fn the_folder_defaults_and_may_come_anywhere() {
        assert_eq!(parsed(&["run"]).unwrap().dir, PathBuf::from("default-dir"));
        for args in [
            &["--dir", r"C:\agents\one", "run"][..],
            &["run", "--dir", r"C:\agents\one"],
            &[r"--dir=C:\agents\one", "run"],
        ] {
            assert_eq!(
                parsed(args).unwrap(),
                Cli {
                    dir: PathBuf::from(r"C:\agents\one"),
                    command: Command::Run
                }
            );
        }
    }

    #[test]
    fn pause_and_resume_parse() {
        assert_eq!(
            command(&["pause"]),
            Command::Pause {
                reason: None,
                drain_timeout: None
            }
        );
        assert_eq!(
            command(&["pause", "--reason", "x", "--drain-timeout", "30"]),
            Command::Pause {
                reason: Some("x".into()),
                drain_timeout: Some(30)
            }
        );
        assert_eq!(
            command(&["--drain-timeout=0", "pause", "--reason=new build"]),
            Command::Pause {
                reason: Some("new build".into()),
                drain_timeout: Some(0)
            }
        );
        assert_eq!(command(&["resume"]), Command::Resume);
    }

    #[test]
    fn tools_mcp_parses_but_is_not_in_the_help() {
        assert_eq!(command(&["tools-mcp"]), Command::ToolsMcp);
        assert!(!USAGE.contains("tools-mcp"));
        assert_eq!(command(&["claude-channel"]), Command::ClaudeChannel);
        assert!(!USAGE.contains("claude-channel"));
    }

    #[test]
    fn mistakes_are_refused_with_a_reason() {
        for (args, reason) in [
            (&[][..], "no command given"),
            (&["SECRET-CODE"], "unknown command"),
            (&["-code=SECRET-CODE", "enroll"], "unknown option"),
            (&["enroll", "-SECRET-CODE"], "unknown option"),
            (&["run", "status"], "unexpected argument"),
            (&["--verbose", "run"], "unknown option --verbose"),
            (&["enroll", "SECRET-CODE"], "unexpected argument"),
            (&["--cod=SECRET-CODE", "enroll"], "unknown option --cod"),
            (&["run", "--dir"], "--dir needs a folder"),
            (&["--dir=", "run"], "--dir needs a folder"),
            (&["--dir", "a", "--dir", "b", "run"], "--dir is given twice"),
            (&["enroll", "--code"], "--code needs the enrollment code"),
            (
                &["enroll", "--code", "  "],
                "--code needs the enrollment code",
            ),
            (&["run", "--code", "x"], "--code belongs to enroll"),
            (&["setup", "--code", "x"], "--code belongs to enroll"),
            (&["pause", "--reason"], "--reason needs a text"),
            (&["pause", "--reason", " "], "--reason needs a text"),
            (
                &["pause", "--reason", "a", "--reason", "b"],
                "--reason is given twice",
            ),
            (
                &["pause", "--drain-timeout"],
                "--drain-timeout needs seconds",
            ),
            (
                &["pause", "--drain-timeout", "soon"],
                "--drain-timeout needs a whole number of seconds",
            ),
            (
                &["pause", "--drain-timeout", "-5"],
                "--drain-timeout needs a whole number of seconds",
            ),
            (&["resume", "--reason", "x"], "--reason belongs to pause"),
            (
                &["run", "--drain-timeout", "5"],
                "--drain-timeout belongs to pause",
            ),
        ] {
            assert_eq!(parsed(args).unwrap_err(), reason, "{args:?}");
        }
    }
}
