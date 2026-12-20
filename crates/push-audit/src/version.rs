//! The audit configuration version: a stable digest of the effective settings.

use std::fmt;
use std::fmt::Write;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::AuditConfig;

/// The SHA-256 of the effective settings as canonical JSON, in lowercase hex.
///
/// Canonical JSON has sorted keys and no spaces, and spells out every default.
/// The same settings therefore give the same version, however they were written.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConfigVersion(String);

impl ConfigVersion {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ConfigVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AuditConfig {
    /// The version that records and startup logs refer to.
    pub fn version(&self) -> ConfigVersion {
        let mut text = String::new();
        write_canonical(&self.to_json(), &mut text);
        let digest = Sha256::digest(text.as_bytes());
        ConfigVersion(
            digest
                .iter()
                .fold(String::with_capacity(64), |mut hex, byte| {
                    let _ = write!(hex, "{byte:02x}");
                    hex
                }),
        )
    }

    /// The effective settings as JSON, every default included.
    pub(crate) fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push(':');
                write_canonical(item, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}
