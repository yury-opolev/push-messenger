//! File attachments, with no I/O: the bytes and the name are untrusted.
//!
//! [`detect`] names the type of a file from its first bytes alone, [`reconcile`] keeps a
//! declared type or extension only when it agrees with that, [`FilePolicy`] decides whether
//! the admin's policy accepts the type, and [`sanitize_file_name`] makes a name safe to show.

mod groups;
mod magic;
mod mp3;
mod name;
mod policy;
mod reconcile;
mod text;
mod zip_names;

#[cfg(test)]
mod tests_detect;
#[cfg(test)]
mod tests_name;
#[cfg(test)]
mod tests_policy;
#[cfg(test)]
mod tests_safety;

pub use name::{MAX_FILE_NAME_BYTES, download_file_name, sanitize_file_name};
pub use policy::{Decision, DenyReason, FilePolicy, PolicyError, PolicyMode};
pub use reconcile::{reconcile, reconciled, stored_extension};

/// The most bytes of a file that [`detect`] reads.
pub const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Every group name an admin may list in a file policy, sorted.
pub fn group_names() -> Vec<&'static str> {
    groups::names()
}

/// The media type of content whose type is unknown.
pub const OCTET_STREAM: &str = groups::OCTET_STREAM;

/// What kind of file the bytes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileFamily {
    Document,
    Text,
    /// HTML and SVG: never rendered, only downloaded.
    Markup,
    Archive,
    Audio,
    Video,
    Image,
    Executable,
    Script,
    Installer,
    Unknown,
}

/// The type found in the bytes of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Detected {
    pub media_type: &'static str,
    pub family: FileFamily,
}

impl Detected {
    /// A known type, or [`OCTET_STREAM`] for a type outside the table.
    pub(crate) fn of(media_type: &str) -> Self {
        groups::lookup(media_type).map_or(
            Self {
                media_type: OCTET_STREAM,
                family: FileFamily::Unknown,
            },
            |entry| Self {
                media_type: entry.media_type,
                family: entry.family,
            },
        )
    }
}

/// Names the type of a file from its first bytes: magic numbers, the entry names of a ZIP
/// container, and a text check. A declared type and a file name play no part. Reads at most
/// [`MAX_HEAD_BYTES`]; unknown content is [`OCTET_STREAM`]. Never panics.
pub fn detect(head: &[u8]) -> Detected {
    let head = &head[..head.len().min(MAX_HEAD_BYTES)];
    let media_type = magic::binary(head)
        .or_else(|| text::sniff(head))
        .unwrap_or(OCTET_STREAM);
    Detected::of(media_type)
}
