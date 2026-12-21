//! Reading a RICH body's template and parameters, for tests and checks.

use serde_json::Value;

/// The template a RICH body names, such as `agent.reply@1`.
pub fn template(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| value.get("tpl").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// A string parameter of a RICH body.
pub fn param(body: &str, name: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .pointer(&format!("/params/{name}"))?
        .as_str()
        .map(str::to_owned)
}
