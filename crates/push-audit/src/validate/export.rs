//! The checks of a forwarding sink: TLS only, and a credential named by key, never given.

use super::{carries_secrets, is_host_and_port, require};
use crate::choices::ExportSinkType;
use crate::config::ExportSink;

pub(super) fn check_export(export: &ExportSink, problems: &mut Vec<String>) {
    match export.endpoint.as_deref() {
        Some(endpoint) if !endpoint.is_empty() => check_endpoint(export.kind, endpoint, problems),
        _ => require(false, "audit.sink.export.endpoint", problems),
    }
    check_secret_key(export, problems);
}

/// Whether `endpoint` is a TLS endpoint of the kind: `https://` for web sinks and
/// `tls://host:port` for syslog, with no path.
fn scheme_allowed(kind: ExportSinkType, endpoint: &str) -> bool {
    match kind {
        ExportSinkType::Syslog => endpoint.strip_prefix("tls://").is_some_and(|rest| {
            is_host_and_port(rest) && rest.contains(':') && !rest.ends_with(':')
        }),
        ExportSinkType::Otlp | ExportSinkType::Webhook => endpoint
            .strip_prefix("https://")
            .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', ':'])),
    }
}

/// Whether `key` can be the name of a key in a Secret: lowercase letters, digits and dashes.
fn is_key_name(key: &str) -> bool {
    (1..=63).contains(&key.len())
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn check_endpoint(kind: ExportSinkType, endpoint: &str, problems: &mut Vec<String>) {
    if carries_secrets(endpoint) {
        problems.push(
            "audit.sink.export.endpoint must not carry a query string, fragment or credentials"
                .to_string(),
        );
    } else if !scheme_allowed(kind, endpoint) {
        problems.push(match kind {
            ExportSinkType::Syslog => {
                "audit.sink.export.endpoint for syslog must be tls://host:port".to_string()
            }
            _ => "audit.sink.export.endpoint for webhook and otlp must start with https://"
                .to_string(),
        });
    }
}

fn check_secret_key(export: &ExportSink, problems: &mut Vec<String>) {
    match (export.kind, export.secret_key.as_deref()) {
        (ExportSinkType::Syslog, Some(_)) => {
            problems.push("audit.sink.export.secretKey is not allowed for syslog".to_string())
        }
        (ExportSinkType::Webhook, None) => {
            problems.push("audit.sink.export.secretKey is required for webhook".to_string())
        }
        (_, Some(key)) if !is_key_name(key) => problems.push(
            "audit.sink.export.secretKey must be a key name of lowercase letters, digits and \
             dashes, up to 63 characters"
                .to_string(),
        ),
        _ => {}
    }
}
