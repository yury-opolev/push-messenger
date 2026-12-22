//! What the audit trail may see of an MCP request that passes through the tray: the host and
//! port of the server, the method and tool, redacted arguments, how it ended and how big the
//! answer was. Never a token, a path, a query or the answer itself.
//!
//! An [`McpObserver`] gets one [`McpSeen`] for each request after it ended. It must not
//! block: the request does not wait for it.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use push_audit::Arguments;
use push_bridge_control::MAX_ARGUMENTS_BYTES;
pub use push_bridge_control::McpOutcome;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{AdapterSession, Connection};

/// One MCP request, after redaction.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpSeen {
    /// The bridge the request is for: the instance id the adapter said it was started by.
    pub instance: Option<String>,
    pub connection: String,
    /// `host` or `host:port`. Never userinfo, a path or a query.
    pub destination: String,
    pub method: String,
    pub tool: Option<String>,
    pub arguments: Option<Value>,
    pub status: McpOutcome,
    /// The JSON-RPC error code of the answer, when it was an error.
    pub error_code: Option<i64>,
    /// The answer's size when the server said it (`Content-Length`).
    pub result_size: Option<u64>,
    pub started_ms: i64,
    pub duration_ms: u64,
}

/// Told of every MCP request of the tray's connections once it ended.
pub trait McpObserver: Send + Sync {
    fn seen(&self, seen: McpSeen);
}

/// The observer that sees nothing.
pub struct NoObserver;

impl McpObserver for NoObserver {
    fn seen(&self, _seen: McpSeen) {}
}

/// What the answer of the server showed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Observed {
    pub result_size: Option<u64>,
    pub error_code: Option<i64>,
}

/// The most characters of a method or tool name kept.
const NAME_MAX: usize = 128;

/// The host and port of `url`, nothing more: no scheme, userinfo, path, query or fragment.
pub fn redact_destination(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

/// The arguments of a `tools/call`, with every secret replaced and floats written as text.
pub fn redacted_arguments(message: &Value) -> Option<Value> {
    if message["method"] != "tools/call" {
        return None;
    }
    let arguments = message.pointer("/params/arguments")?;
    let redacted: Value = Arguments::redacted(arguments.clone()).into();
    // Arguments the bridge would refuse as too big leave the call without them, not out.
    (redacted.to_string().len() <= MAX_ARGUMENTS_BYTES).then_some(redacted)
}

/// A name that is a plain word of a protocol, else nothing.
fn plain_name(name: &str) -> Option<String> {
    let plain = !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./:".contains(c));
    plain.then(|| name.to_owned())
}

fn now_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

/// When a request started.
pub(super) struct Started {
    at_ms: i64,
    instant: tokio::time::Instant,
}

impl Started {
    pub fn now() -> Self {
        Self {
            at_ms: now_ms(),
            instant: tokio::time::Instant::now(),
        }
    }
}

/// How a request ended, from the error text it failed with.
fn outcome_of(result: &Result<Observed, String>) -> McpOutcome {
    match result {
        Ok(observed) if observed.error_code.is_some() => McpOutcome::Error,
        Ok(_) => McpOutcome::Ok,
        Err(error) if error == "signed out" => McpOutcome::Cancelled,
        Err(error)
            if error.contains("timed out")
                || error == "MCP stream expired"
                || error == "MCP stream idle" =>
        {
            McpOutcome::TimedOut
        }
        Err(_) => McpOutcome::Error,
    }
}

/// What a request that ended was.
pub(super) struct Ended<'a> {
    pub connection: &'a Connection,
    pub session: &'a AdapterSession,
    pub message: &'a Value,
    pub started: &'a Started,
}

/// Reports a request that ended to `observer`. A message without an id is a notification,
/// not a call, and is not reported.
pub(super) fn report(
    observer: &Arc<dyn McpObserver>,
    ended: &Ended<'_>,
    result: &Result<Observed, String>,
) {
    let Ended {
        connection,
        session,
        message,
        started,
    } = *ended;
    let (Some(_), Some(method)) = (message.get("id"), message["method"].as_str()) else {
        return;
    };
    let Some(destination) = redact_destination(&connection.config.url) else {
        return;
    };
    let observed = result.as_ref().copied().unwrap_or_default();
    let tool = message
        .pointer("/params/name")
        .and_then(Value::as_str)
        .filter(|_| method == "tools/call")
        .and_then(plain_name);
    let elapsed = started.instant.elapsed().as_millis();
    observer.seen(McpSeen {
        instance: session.instance.clone(),
        connection: connection.config.name.clone(),
        destination,
        method: plain_name(method).unwrap_or_else(|| "unknown".to_owned()),
        tool,
        arguments: redacted_arguments(message),
        status: outcome_of(result),
        error_code: observed.error_code,
        result_size: observed.result_size,
        started_ms: started.at_ms,
        duration_ms: u64::try_from(elapsed).unwrap_or(u64::MAX),
    });
}

/// A channel whose messages go on to `sender`, and the JSON-RPC error code of the answer to
/// request `id`, if it was an error. Dropping the channel ends the task.
pub(super) fn tap(
    sender: mpsc::Sender<Value>,
    id: Option<Value>,
) -> (mpsc::Sender<Value>, JoinHandle<Option<i64>>) {
    let (tap, mut tapped) = mpsc::channel::<Value>(32);
    let task = tokio::spawn(async move {
        let mut error_code = None;
        while let Some(message) = tapped.recv().await {
            if id.is_some() && message.get("id") == id.as_ref() {
                error_code = message.pointer("/error/code").and_then(Value::as_i64);
            }
            if sender.send(message).await.is_err() {
                break;
            }
        }
        error_code
    });
    (tap, task)
}

/// The error code the tap found. A request that failed, timed out or was cancelled does not
/// wait for the tap, and one that finished waits only for what is left of its lifetime: a
/// slow adapter must not hold the request open.
pub(super) async fn finish_tap(
    mut task: JoinHandle<Option<i64>>,
    remaining: Option<std::time::Duration>,
) -> Option<i64> {
    let Some(remaining) = remaining else {
        task.abort();
        return None;
    };
    match tokio::time::timeout(remaining, &mut task).await {
        Ok(found) => found.ok().flatten(),
        Err(_) => {
            task.abort();
            None
        }
    }
}

#[cfg(test)]
mod tests;
