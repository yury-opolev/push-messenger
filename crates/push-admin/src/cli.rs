//! The command line. Credentials come only from the environment, never from arguments.

use std::collections::HashMap;

use chrono::NaiveDate;
use uuid::Uuid;

pub const USAGE: &str = "\
usage:
  push-admin audit export --from <YYYY-MM-DD> --to <YYYY-MM-DD> --out <target>
                          [--conversation <id>] [--user <id> | --agent <id>]
                          [--as author|member|both] [--server <url>] [--json]
  push-admin audit load --from <YYYY-MM-DD> --to <YYYY-MM-DD>
                        [--conversation <id>] [--user <id> | --agent <id>]
                        [--as author|member|both] [--server <url>] [--json]
  push-admin audit erase --subject <id> --reason <label> [--through <YYYY-MM>]
                         [--server <url>] [--json]
  push-admin audit status [--server <url>] [--json]

The server is --server or PUSH_ADMIN_URL. The credential is PUSH_ADMIN_TOKEN, or
PUSH_ADMIN_ENTRA_TOKEN for a Microsoft Entra ID token; either may be set as a _FILE.
The target is a directory or blob://<account>/<container>[/<prefix>] that the server allows.
A load brings finalized days back into the hot store for a time, and records who asked.
An erase destroys the data keys of one account, so its sealed payloads cannot be read again.";

/// Why the arguments are not a command. The text is for the person at the terminal.
#[derive(Debug, PartialEq, Eq)]
pub struct UsageError(pub String);

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Export(ExportArgs),
    Load(LoadArgs),
    Erase(EraseArgs),
    Status(StatusArgs),
}

/// A person or an agent that an export filters on.
#[derive(Debug, PartialEq, Eq)]
pub struct ActorArg {
    pub id: Uuid,
    /// `author`, `member` or `both`.
    pub mode: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ExportArgs {
    pub from: String,
    pub to: String,
    pub out: String,
    pub conversation: Option<Uuid>,
    pub actor: Option<ActorArg>,
    pub server: Option<String>,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct LoadArgs {
    pub from: String,
    pub to: String,
    pub conversation: Option<Uuid>,
    pub actor: Option<ActorArg>,
    pub server: Option<String>,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct EraseArgs {
    pub subject: Uuid,
    pub reason: String,
    /// The last month to destroy, written `YYYY-MM`.
    pub through: Option<String>,
    pub server: Option<String>,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StatusArgs {
    pub server: Option<String>,
    pub json: bool,
}

fn usage_error(message: impl std::fmt::Display) -> UsageError {
    UsageError(format!("{message}\n{USAGE}"))
}

/// Reads a command from the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Command, UsageError> {
    let Some((first, rest)) = args.split_first() else {
        return Err(UsageError(USAGE.to_string()));
    };
    match first.as_str() {
        "--help" | "-h" | "help" => Ok(Command::Help),
        "audit" => audit(rest),
        other => Err(usage_error(format!("unknown command {other}"))),
    }
}

fn audit(args: &[String]) -> Result<Command, UsageError> {
    let Some((name, rest)) = args.split_first() else {
        return Err(UsageError(USAGE.to_string()));
    };
    if matches!(name.as_str(), "--help" | "-h") || rest.iter().any(|arg| arg == "--help") {
        return Ok(Command::Help);
    }
    match name.as_str() {
        "export" => export(rest).map(Command::Export),
        "load" => load(rest).map(Command::Load),
        "erase" => erase(rest).map(Command::Erase),
        "status" => status(rest).map(Command::Status),
        other => Err(usage_error(format!("unknown command audit {other}"))),
    }
}

/// The flags of a command: those with a value, and the switches.
struct Flags {
    values: HashMap<String, String>,
    switches: Vec<String>,
}

impl Flags {
    fn parse(args: &[String], values: &[&str], switches: &[&str]) -> Result<Flags, UsageError> {
        let mut flags = Flags {
            values: HashMap::new(),
            switches: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            if switches.contains(&flag.as_str()) {
                flags.switches.push(flag.clone());
                continue;
            }
            if !values.contains(&flag.as_str()) {
                return Err(usage_error(format!("unknown argument {flag}")));
            }
            let value = args
                .next()
                .ok_or_else(|| usage_error(format!("{flag} needs a value")))?;
            if flags.values.insert(flag.clone(), value.clone()).is_some() {
                return Err(usage_error(format!("{flag} is given twice")));
            }
        }
        Ok(flags)
    }

    fn required(&self, flag: &str) -> Result<String, UsageError> {
        self.optional(flag)
            .ok_or_else(|| usage_error(format!("{flag} is required")))
    }

    fn optional(&self, flag: &str) -> Option<String> {
        self.values.get(flag).cloned()
    }

    fn switch(&self, flag: &str) -> bool {
        self.switches.iter().any(|given| given == flag)
    }

    fn id(&self, flag: &str) -> Result<Option<Uuid>, UsageError> {
        self.optional(flag)
            .map(|text| {
                Uuid::parse_str(&text)
                    .map_err(|_| usage_error(format!("{flag} must be an id such as a UUID")))
            })
            .transpose()
    }
}

fn day(flags: &Flags, flag: &str) -> Result<String, UsageError> {
    let text = flags.required(flag)?;
    match NaiveDate::parse_from_str(&text, "%Y-%m-%d") {
        Ok(_) => Ok(text),
        Err(_) => Err(usage_error(format!(
            "{flag} must be a day written YYYY-MM-DD"
        ))),
    }
}

fn export(args: &[String]) -> Result<ExportArgs, UsageError> {
    let values = [
        "--from",
        "--to",
        "--out",
        "--conversation",
        "--user",
        "--agent",
        "--as",
        "--server",
    ];
    let flags = Flags::parse(args, &values, &["--json"])?;
    Ok(ExportArgs {
        from: day(&flags, "--from")?,
        to: day(&flags, "--to")?,
        out: flags.required("--out")?,
        conversation: flags.id("--conversation")?,
        actor: actor(&flags)?,
        server: flags.optional("--server"),
        json: flags.switch("--json"),
    })
}

fn load(args: &[String]) -> Result<LoadArgs, UsageError> {
    let values = [
        "--from",
        "--to",
        "--conversation",
        "--user",
        "--agent",
        "--as",
        "--server",
    ];
    let flags = Flags::parse(args, &values, &["--json"])?;
    Ok(LoadArgs {
        from: day(&flags, "--from")?,
        to: day(&flags, "--to")?,
        conversation: flags.id("--conversation")?,
        actor: actor(&flags)?,
        server: flags.optional("--server"),
        json: flags.switch("--json"),
    })
}

fn erase(args: &[String]) -> Result<EraseArgs, UsageError> {
    let values = ["--subject", "--reason", "--through", "--server"];
    let flags = Flags::parse(args, &values, &["--json"])?;
    let through = flags.optional("--through");
    if let Some(month) = &through
        && NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").is_err()
    {
        return Err(usage_error("--through must be a month written YYYY-MM"));
    }
    let subject = flags
        .id("--subject")?
        .ok_or_else(|| usage_error("--subject is required"))?;
    Ok(EraseArgs {
        subject,
        reason: flags.required("--reason")?,
        through,
        server: flags.optional("--server"),
        json: flags.switch("--json"),
    })
}

/// The person or agent to filter on, and how: as author, as member, or both.
fn actor(flags: &Flags) -> Result<Option<ActorArg>, UsageError> {
    let (user, agent) = (flags.id("--user")?, flags.id("--agent")?);
    let id = match (user, agent) {
        (Some(_), Some(_)) => {
            return Err(usage_error("--user and --agent cannot be given together"));
        }
        (Some(id), None) | (None, Some(id)) => id,
        (None, None) if flags.optional("--as").is_some() => {
            return Err(usage_error("--as needs --user or --agent"));
        }
        (None, None) => return Ok(None),
    };
    let mode = match flags.optional("--as").as_deref() {
        None | Some("both") => "both",
        Some("author") => "author",
        Some("member") => "member",
        Some(_) => return Err(usage_error("--as must be author, member or both")),
    };
    Ok(Some(ActorArg { id, mode }))
}

fn status(args: &[String]) -> Result<StatusArgs, UsageError> {
    let flags = Flags::parse(args, &["--server"], &["--json"])?;
    Ok(StatusArgs {
        server: flags.optional("--server"),
        json: flags.switch("--json"),
    })
}

#[cfg(test)]
mod tests;
