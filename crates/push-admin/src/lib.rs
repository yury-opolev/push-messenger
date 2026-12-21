//! push-admin: the operator's command line (docs/audit-trail.md, "Admin access").
//!
//! A thin client of the admin listener: it names what to export and where, and the server does
//! the work and writes the package. Exit codes: 0 done, 1 failed, 2 usage or setup, 3 refused
//! by the server, 4 done but gaps were reported.

pub mod cli;
pub mod client;
pub mod output;

use std::io::Write;

use push_credentials::{ConfigProblem, application_secret};
use serde_json::{Value, json};
use uuid::Uuid;

use cli::{ActorArg, Command, EraseArgs, ExportArgs, LoadArgs, StatusArgs, USAGE, UsageError};
use client::{Client, ClientError, Credential};

pub const DONE: u8 = 0;
pub const FAILED: u8 = 1;
pub const USAGE_ERROR: u8 = 2;
pub const REFUSED: u8 = 3;
pub const GAPS: u8 = 4;

const SERVER_VARIABLE: &str = "PUSH_ADMIN_URL";
const TOKEN_VARIABLE: &str = "PUSH_ADMIN_TOKEN";
const ENTRA_VARIABLE: &str = "PUSH_ADMIN_ENTRA_TOKEN";

type Lookup<'env> = &'env dyn Fn(&str) -> Option<String>;

/// What a command printed and how it ends.
struct Done {
    text: String,
    code: u8,
}

/// Why a command did not finish.
enum Failure {
    /// The server or the credential is not set, or is not valid.
    Setup(String),
    Call(ClientError),
}

/// Runs the command in `args`, reading the environment through `lookup`.
pub async fn run(
    args: &[String],
    lookup: Lookup<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    push_credentials::install_crypto_provider();
    let command = match cli::parse(args) {
        Ok(command) => command,
        Err(UsageError(text)) => {
            let _ = writeln!(err, "push-admin: {text}");
            return USAGE_ERROR;
        }
    };
    let result = match command {
        Command::Help => {
            let _ = writeln!(out, "{USAGE}");
            return DONE;
        }
        Command::Export(export) => export_command(&export, lookup).await,
        Command::Load(load) => load_command(&load, lookup).await,
        Command::Erase(erase) => erase_command(&erase, lookup).await,
        Command::Status(status) => status_command(&status, lookup).await,
    };
    match result {
        Ok(done) => {
            let _ = write!(out, "{}", done.text);
            done.code
        }
        Err(failure) => {
            let (message, code) = match failure {
                Failure::Setup(message) => (message, USAGE_ERROR),
                Failure::Call(error @ ClientError::Refused { .. }) => (error.to_string(), REFUSED),
                Failure::Call(error) => (error.to_string(), FAILED),
            };
            let _ = writeln!(err, "push-admin: {message}");
            code
        }
    }
}

async fn status_command(args: &StatusArgs, lookup: Lookup<'_>) -> Result<Done, Failure> {
    let client = client_for(args.server.as_deref(), lookup)?;
    let status = client.status().await.map_err(Failure::Call)?;
    let text = if args.json {
        pretty(&status)
    } else {
        output::render_status(&status)
    };
    Ok(Done { text, code: DONE })
}

async fn export_command(args: &ExportArgs, lookup: Lookup<'_>) -> Result<Done, Failure> {
    let client = client_for(args.server.as_deref(), lookup)?;
    let export = client
        .export(&export_body(args))
        .await
        .map_err(Failure::Call)?;
    let text = if args.json {
        pretty(&export)
    } else {
        output::render_export(&export)
    };
    let code = if output::is_complete(&export) {
        DONE
    } else {
        GAPS
    };
    Ok(Done { text, code })
}

async fn load_command(args: &LoadArgs, lookup: Lookup<'_>) -> Result<Done, Failure> {
    let client = client_for(args.server.as_deref(), lookup)?;
    let body = scope_body(&args.from, &args.to, args.conversation, args.actor.as_ref());
    let load = client.load(&body).await.map_err(Failure::Call)?;
    let text = if args.json {
        pretty(&load)
    } else {
        output::render_load(&load)
    };
    let code = if output::is_fully_loaded(&load) {
        DONE
    } else {
        GAPS
    };
    Ok(Done { text, code })
}

async fn erase_command(args: &EraseArgs, lookup: Lookup<'_>) -> Result<Done, Failure> {
    let client = client_for(args.server.as_deref(), lookup)?;
    let mut body = json!({ "subject": args.subject, "reason": args.reason });
    if let Some(month) = &args.through {
        body["through_month"] = json!(month);
    }
    let erased = client.erase(&body).await.map_err(Failure::Call)?;
    let text = if args.json {
        pretty(&erased)
    } else {
        output::render_erase(&erased)
    };
    Ok(Done { text, code: DONE })
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default() + "\n"
}

/// The request body of an export: its scope and its target.
fn export_body(args: &ExportArgs) -> Value {
    let mut body = scope_body(&args.from, &args.to, args.conversation, args.actor.as_ref());
    body["target"] = json!(args.out);
    body
}

/// The days and filters of a request: what the server needs and nothing it does not.
fn scope_body(from: &str, to: &str, conversation: Option<Uuid>, actor: Option<&ActorArg>) -> Value {
    let mut body = json!({ "from": from, "to": to });
    if let Some(conversation) = conversation {
        body["conversation"] = json!(conversation);
    }
    if let Some(actor) = actor {
        body["actor"] = json!({ "id": actor.id, "mode": actor.mode });
    }
    body
}
fn client_for(server: Option<&str>, lookup: Lookup<'_>) -> Result<Client, Failure> {
    let server = server
        .map(str::to_string)
        .or_else(|| lookup(SERVER_VARIABLE).filter(|url| !url.trim().is_empty()))
        .ok_or_else(|| {
            Failure::Setup(format!(
                "name the server with --server or {SERVER_VARIABLE}"
            ))
        })?;
    Client::new(server.trim(), credential(lookup)?).map_err(Failure::Call)
}

/// The operator token, or an Entra ID token. Exactly one of them must be set.
fn credential(lookup: Lookup<'_>) -> Result<Credential, Failure> {
    let read = |name: &'static str| {
        application_secret(lookup, name).map_err(|problem| Failure::Setup(describe(&problem)))
    };
    match (read(TOKEN_VARIABLE)?, read(ENTRA_VARIABLE)?) {
        (Some(_), Some(_)) => Err(Failure::Setup(format!(
            "set {TOKEN_VARIABLE} or {ENTRA_VARIABLE}, not both"
        ))),
        (Some(token), None) | (None, Some(token)) => Ok(Credential(token)),
        (None, None) => Err(Failure::Setup(format!(
            "set {TOKEN_VARIABLE}, or {ENTRA_VARIABLE} with a token from \
             `az account get-access-token --scope api://<client id>/.default`"
        ))),
    }
}

fn describe(problem: &ConfigProblem) -> String {
    match problem {
        ConfigProblem::Missing(name) => format!("{name} is not set"),
        ConfigProblem::Invalid { name, reason } => format!("{name}: {reason}"),
    }
}

#[cfg(test)]
mod tests;
