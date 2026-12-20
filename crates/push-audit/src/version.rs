//! The audit configuration version: a stable digest of the effective settings.

use std::fmt;

use serde_json::Value;

use crate::canonical::canonical_json;
use crate::config::AuditConfig;
use crate::hash::Hash;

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
        // Settings hold only whole numbers, so they always have a canonical form.
        let text = canonical_json(&self.to_json()).unwrap_or_default();
        ConfigVersion(Hash::of(&[text.as_bytes()]).to_string())
    }

    /// The effective settings as JSON, every default included.
    pub(crate) fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}
