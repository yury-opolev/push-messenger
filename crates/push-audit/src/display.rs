//! The one-line summary of the effective settings for the startup log.

use std::fmt;

use serde_json::Value;

use crate::config::{AuditConfig, ExportSink, Exports, PrimarySink};
use crate::validate::{authority, is_url};

const REDACTED: &str = "[redacted]";

/// The effective settings without the trail key reference or export endpoint details.
pub struct Redacted<'config>(&'config AuditConfig);

impl AuditConfig {
    /// The settings in a form that is safe to log.
    pub fn redacted(&self) -> Redacted<'_> {
        Redacted(self)
    }
}

impl fmt::Display for Redacted<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut settings = self.0.to_json();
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
                .for_each(redact_endpoint);
        }
        if let Some(Value::Array(targets)) = settings.pointer_mut("/exports/allowedTargets") {
            for target in targets.iter_mut() {
                if let Some(text) = target.as_str() {
                    *target = Value::from(redact_target(text));
                }
            }
        }
        write!(
            formatter,
            "audit configuration version={} settings={settings}",
            self.0.version()
        )
    }
}

/// Keeps the scheme, host and port, or hides the whole endpoint when they cannot be verified.
fn redact_endpoint(endpoint: &mut Value) {
    if let Some(text) = endpoint.as_str() {
        *endpoint = Value::from(origin(text).unwrap_or_else(|| REDACTED.to_string()));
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

/// A DNS name, IPv4 address or bracketed IPv6 address, with an optional numeric port.
fn is_host_and_port(text: &str) -> bool {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((address, port)) if is_ipv6(address) => ("ipv6", port),
            _ => return false,
        },
        None => text.split_at(text.find(':').unwrap_or(text.len())),
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|d| d.is_ascii_digit()));
    port_ok && is_name(host)
}

fn is_ipv6(address: &str) -> bool {
    !address.is_empty()
        && address
            .chars()
            .all(|c| c.is_ascii_hexdigit() || ":.".contains(c))
}

fn is_name(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-.".contains(c))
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
