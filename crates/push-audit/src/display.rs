//! The one-line summary of the effective settings for the startup log.

use std::fmt;

use serde_json::Value;

use crate::config::AuditConfig;
use crate::validate::authority;

const REDACTED: &str = "[redacted]";

/// The effective settings without the trail key reference or export endpoint paths.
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
        write!(
            formatter,
            "audit configuration version={} settings={settings}",
            self.0.version()
        )
    }
}

/// Keeps the scheme and the host and port, without a user name, path or query.
fn redact_endpoint(endpoint: &mut Value) {
    if let Some(text) = endpoint.as_str() {
        let host = authority(text);
        let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
        let origin = match text.split_once("://") {
            Some((scheme, _)) => format!("{scheme}://{host}"),
            None => host.to_string(),
        };
        *endpoint = Value::from(origin);
    }
}
