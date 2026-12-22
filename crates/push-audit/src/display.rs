//! The one-line summary of the effective settings for the startup log.

use std::fmt;

use serde_json::Value;

use crate::config::{AuditConfig, ExportSink, Exports, HotPostgres, PrimarySink};
use crate::validate::{authority, is_host_and_port, is_url};

const REDACTED: &str = "[redacted]";

/// The effective settings without the trail key reference or export endpoint details.
pub struct Redacted<'config>(&'config AuditConfig);

impl AuditConfig {
    /// The settings in a form that is safe to log.
    pub fn redacted(&self) -> Redacted<'_> {
        Redacted(self)
    }

    /// The effective settings as JSON, without the trail key reference or export endpoint
    /// details: what the log line and the `audit.config` record show.
    pub fn redacted_settings(&self) -> Value {
        let mut settings = self.to_json();
        if let Some(key) = settings
            .pointer_mut("/sink/primary/keyRef")
            .filter(|key| !key.is_null())
        {
            *key = Value::from(REDACTED);
        }
        if let Some(Value::Array(exports)) = settings.pointer_mut("/sink/export") {
            exports
                .iter_mut()
                .filter_map(|export| export.get_mut("endpoint"))
                .for_each(|endpoint| rewrite(endpoint, redact_endpoint));
        }
        if let Some(host) = settings.pointer_mut("/hot/postgres/host") {
            rewrite(host, |text| redact_host(text).to_string());
        }
        if let Some(Value::Array(targets)) = settings.pointer_mut("/exports/allowedTargets") {
            targets
                .iter_mut()
                .for_each(|target| rewrite(target, redact_target));
        }
        settings
    }
}

impl fmt::Display for Redacted<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "audit configuration version={} settings={}",
            self.0.version(),
            self.0.redacted_settings()
        )
    }
}

/// Replaces a string value with its redacted form; other values stay as they are.
fn rewrite(value: &mut Value, redact: impl Fn(&str) -> String) {
    if let Some(text) = value.as_str() {
        *value = Value::from(redact(text));
    }
}

/// Keeps the scheme, host and port, or hides the whole endpoint when they cannot be verified.
fn redact_endpoint(endpoint: &str) -> String {
    origin(endpoint).unwrap_or_else(|| REDACTED.to_string())
}

/// A host name with an optional port as it is; anything else, such as a connection URL, hidden.
fn redact_host(host: &str) -> &str {
    if is_host_and_port(host) {
        host
    } else {
        REDACTED
    }
}

/// A local path as it is; a URL as its scheme, host, port and path, or hidden when unverified.
fn redact_target(target: &str) -> String {
    if !is_url(target) {
        return target.to_string();
    }
    let Some(origin) = origin(target) else {
        return REDACTED.to_string();
    };
    let rest = target.split_once("://").map_or("", |(_, rest)| rest);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let path = rest.find('/').map_or("", |slash| &rest[slash..]);
    format!("{origin}{path}")
}

/// The scheme, host and port of an endpoint, without a user name, path, query or fragment.
fn origin(endpoint: &str) -> Option<String> {
    let host = authority(endpoint);
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if !is_host_and_port(host) {
        return None;
    }
    match endpoint.split_once("://") {
        Some((scheme, _)) if is_scheme(scheme) => Some(format!("{scheme}://{host}")),
        Some(_) => None,
        None => Some(host.to_string()),
    }
}

fn is_scheme(scheme: &str) -> bool {
    scheme.starts_with(|first: char| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|next| next.is_ascii_alphanumeric() || "+-.".contains(next))
}

impl fmt::Debug for PrimarySink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PrimarySink")
            .field("kind", &self.kind)
            .field("provider", &self.provider)
            .field("container", &self.container)
            .field("key_ref", &self.key_ref.as_ref().map(|_| REDACTED))
            .finish()
    }
}

impl fmt::Debug for ExportSink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let endpoint = self
            .endpoint
            .as_deref()
            .map(|endpoint| origin(endpoint).unwrap_or_else(|| REDACTED.to_string()));
        formatter
            .debug_struct("ExportSink")
            .field("kind", &self.kind)
            .field("endpoint", &endpoint)
            .field("credential_key", &self.secret_key)
            .finish()
    }
}

impl fmt::Debug for Exports {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let targets: Vec<String> = self
            .allowed_targets
            .iter()
            .map(|target| redact_target(target))
            .collect();
        formatter
            .debug_struct("Exports")
            .field("allowed_targets", &targets)
            .field("expiry_days", &self.expiry_days)
            .field("label", &self.label)
            .finish()
    }
}

impl fmt::Debug for HotPostgres {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HotPostgres")
            .field("host", &self.host.as_deref().map(redact_host))
            .field("database", &self.database)
            .field("auth", &self.auth)
            .finish()
    }
}
