//! A bridge's `config.json`, which the tray only reads.

use std::io::Read;
use std::path::Path;

const MAX_BYTES: u64 = 65_536;

/// The file in the bridge folder `dir`; `None` when it is missing, malformed or too large.
pub(crate) fn read(dir: &Path) -> Option<serde_json::Value> {
    let mut bytes = Vec::new();
    std::fs::File::open(dir.join("config.json"))
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()
}
