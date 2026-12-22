//! Tells ZIP-based formats apart by entry names, without decompressing anything.
//!
//! Only the head of the file is seen, so this reads local file headers from the start (they
//! carry the name and the size of each entry) and any central directory entries that fit in
//! the head. Nothing is inflated, so a zip bomb costs no more than any other bytes.

const LOCAL: &[u8] = b"PK\x03\x04";
const CENTRAL: &[u8] = b"PK\x01\x02";
const LOCAL_HEADER_BYTES: usize = 30;
const CENTRAL_HEADER_BYTES: usize = 46;
const MAX_ENTRIES: usize = 512;
const MAX_MIMETYPE_BYTES: usize = 128;
const ODF_PREFIX: &str = "application/vnd.oasis.opendocument.";

struct Entries {
    names: Vec<String>,
    mimetype: Option<String>,
}

/// The media type of a ZIP container.
pub(super) fn classify(head: &[u8]) -> &'static str {
    let entries = read(head);
    let has = |name: &str| entries.names.iter().any(|entry| entry == name);
    let starts = |prefix: &str| entries.names.iter().any(|entry| entry.starts_with(prefix));
    let ends = |suffix: &str| entries.names.iter().any(|entry| entry.ends_with(suffix));
    if has("androidmanifest.xml") || has("classes.dex") {
        "application/vnd.android.package-archive"
    } else if has("appxmanifest.xml") || has("appxblockmap.xml") {
        "application/vnd.ms-appx"
    } else if has("meta-inf/manifest.mf") || ends(".class") {
        "application/java-archive"
    } else if starts("word/") {
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    } else if starts("xl/") {
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
    } else if starts("ppt/") {
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
    } else {
        entries
            .mimetype
            .as_deref()
            .and_then(opendocument)
            .unwrap_or("application/zip")
    }
}

fn opendocument(mimetype: &str) -> Option<&'static str> {
    match mimetype.strip_prefix(ODF_PREFIX)? {
        "text" => Some("application/vnd.oasis.opendocument.text"),
        "spreadsheet" => Some("application/vnd.oasis.opendocument.spreadsheet"),
        "presentation" => Some("application/vnd.oasis.opendocument.presentation"),
        "graphics" => Some("application/vnd.oasis.opendocument.graphics"),
        _ => None,
    }
}

fn read(head: &[u8]) -> Entries {
    let mut entries = Entries {
        names: Vec::new(),
        mimetype: None,
    };
    read_local(head, &mut entries);
    read_central(head, &mut entries);
    entries
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    let raw = bytes.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_le_bytes([raw[0], raw[1]])))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    let raw = bytes.get(at..at.checked_add(4)?)?;
    usize::try_from(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]])).ok()
}

fn name_of(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).to_ascii_lowercase()
}

/// Walks local headers from the start. It stops at the first entry whose size is not in its
/// header (a data descriptor follows the data) or that does not fit in the head.
fn read_local(head: &[u8], entries: &mut Entries) {
    let mut at = 0;
    while entries.names.len() < MAX_ENTRIES && head.get(at..at + LOCAL.len()) == Some(LOCAL) {
        let Some(next) = local_entry(head, at, entries) else {
            return;
        };
        at = next;
    }
}

/// Records the entry at `at` and returns where the next one starts.
fn local_entry(head: &[u8], at: usize, entries: &mut Entries) -> Option<usize> {
    let flags = u16_at(head, at + 6)?;
    let method = u16_at(head, at + 8)?;
    let size = u32_at(head, at + 18)?;
    let name_len = u16_at(head, at + 26)?;
    let extra_len = u16_at(head, at + 28)?;
    let name_at = at + LOCAL_HEADER_BYTES;
    let raw = head.get(name_at..name_at + name_len)?;
    let name = name_of(raw);
    let data_at = name_at + name_len + extra_len;
    if name == "mimetype" && method == 0 && size <= MAX_MIMETYPE_BYTES {
        let data = head.get(data_at..data_at.checked_add(size)?);
        entries.mimetype = data.map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned());
    }
    entries.names.push(name);
    if flags & 8 != 0 && size == 0 {
        return None;
    }
    data_at.checked_add(size)
}

/// Finds central directory entries anywhere in the head.
fn read_central(head: &[u8], entries: &mut Entries) {
    let mut at = 0;
    while entries.names.len() < MAX_ENTRIES {
        let Some(found) = head.get(at..).and_then(|rest| position(rest, CENTRAL)) else {
            return;
        };
        let start = at + found;
        at = start + CENTRAL.len();
        let Some(name_len) = u16_at(head, start + 28) else {
            return;
        };
        let name_at = start + CENTRAL_HEADER_BYTES;
        if let Some(raw) = head.get(name_at..name_at + name_len) {
            entries.names.push(name_of(raw));
        }
    }
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
