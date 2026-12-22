//! Fields that were removed from `config.json` and are refused with a pointer to their successor.

use serde::Deserialize;

/// A removed field that was written in `config.json`; its value is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Removed;

/// Records that a field is present, whatever its value (`null` included).
pub(super) fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Removed>, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer)?;
    Ok(Some(Removed))
}
