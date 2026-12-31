//! `record_mcp`: a control client tells the bridge about one MCP request that passed through it, so
//! the audit trail can show what the agent called (docs/audit-trail.md, "Agent actions").
//!
//! This is the one request of the control channel that carries content: tool arguments.
//! A control client redacts them first, and the bridge checks them again before it sends anything.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::{ErrorBody, bad_request};

/// The most bytes of arguments in one record.
pub const MAX_ARGUMENTS_BYTES: usize = 16 * 1024;
/// The longest name of a connection, a method or a tool.
const MAX_NAME: usize = 128;
/// The longest destination: a host name of 253 characters, a colon and a port.
const MAX_DESTINATION: usize = 260;

/// How an MCP request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpOutcome {
    Ok,
    Error,
    TimedOut,
    Cancelled,
}

/// One MCP request, as a control client saw it. Unknown fields are refused, so a field that holds a
/// secret cannot be added by accident.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpRecord {
    /// The connection's name.
    pub connection: String,
    /// The host of the MCP server with its port when it has one. Never a path or a query.
    pub destination: String,
    /// The JSON-RPC method, such as `tools/call`.
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The tool's arguments after a control client's redaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
    pub status: McpOutcome,
    /// The JSON-RPC error code of a single error answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<i64>,
    /// The size of the answer in bytes, when the server said it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_size: Option<u64>,
    /// When the request started, in milliseconds since the Unix epoch.
    pub started_ms: i64,
    pub duration_ms: u64,
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_NAME
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./:".contains(c))
}

/// A host name or address with an optional port, in one word, with no scheme, path, query,
/// fragment or credentials.
fn is_destination(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_DESTINATION
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-.:[]".contains(c))
}

impl McpRecord {
    /// Why the record is refused, if it is.
    pub fn check(&self) -> Result<(), &'static str> {
        if !is_name(&self.connection) {
            return Err("connection is not a plain name");
        }
        if !is_destination(&self.destination) {
            return Err("destination is not a host with an optional port");
        }
        if !is_name(&self.method) || self.tool.as_deref().is_some_and(|tool| !is_name(tool)) {
            return Err("method and tool are plain names");
        }
        let arguments = self
            .arguments
            .as_ref()
            .map_or(0, |value| value.to_string().len());
        if arguments > MAX_ARGUMENTS_BYTES {
            return Err("arguments are too big");
        }
        Ok(())
    }
}

/// Reads the params of a `record_mcp` request line.
pub(crate) fn parse(id: u64, params: Option<Value>) -> Result<McpRecord, (Option<u64>, ErrorBody)> {
    let record: McpRecord = serde_json::from_value(params.unwrap_or(Value::Null))
        .map_err(|_| bad_request(Some(id), "bad record_mcp params"))?;
    record
        .check()
        .map_err(|reason| bad_request(Some(id), reason))?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn params() -> Value {
        json!({
            "connection": "notes",
            "destination": "api.example.com:8443",
            "method": "tools/call",
            "tool": "search",
            "arguments": {"query": "weekly report"},
            "status": "ok",
            "result_size": 120,
            "started_ms": 1_700_000_000_000_i64,
            "duration_ms": 35
        })
    }

    fn refused(params: Value) -> String {
        parse(3, Some(params)).unwrap_err().1.message
    }

    #[test]
    fn a_record_with_a_host_and_redacted_arguments_is_read() {
        let record = parse(3, Some(params())).unwrap();

        assert_eq!(record.destination, "api.example.com:8443");
        assert_eq!(record.status, McpOutcome::Ok);
        assert_eq!(record.tool.as_deref(), Some("search"));
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let mut with_token = params();
        with_token["authorization"] = json!("Bearer abc");

        assert_eq!(refused(with_token), "bad record_mcp params");
    }

    #[test]
    fn a_destination_with_a_query_path_user_or_scheme_is_refused() {
        for destination in [
            "api.example.com/path?code=x",
            "https://api.example.com",
            "user:pass@api.example.com",
            "api.example.com?x=1",
            "api.example.com#frag",
            "",
        ] {
            let mut record = params();
            record["destination"] = json!(destination);

            assert_eq!(
                refused(record),
                "destination is not a host with an optional port",
                "{destination}"
            );
        }
    }

    #[test]
    fn an_ipv6_destination_with_a_port_is_read() {
        let mut record = params();
        record["destination"] = json!("[::1]:8080");

        assert!(parse(3, Some(record)).is_ok());
    }

    #[test]
    fn arguments_over_sixteen_kib_are_refused() {
        let mut record = params();
        record["arguments"] = json!({"text": "a".repeat(MAX_ARGUMENTS_BYTES)});

        assert_eq!(refused(record), "arguments are too big");
    }

    #[test]
    fn names_are_plain() {
        let mut record = params();
        record["tool"] = json!("search; rm -rf");

        assert_eq!(refused(record), "method and tool are plain names");
    }

    #[test]
    fn missing_params_are_bad_requests_with_the_id() {
        let (id, error) = parse(9, None).unwrap_err();

        assert_eq!((id, error.code.as_str()), (Some(9), "bad_request"));
    }
}
