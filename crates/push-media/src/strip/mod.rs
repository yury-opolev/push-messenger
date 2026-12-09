//! Metadata stripping by allowlist, at the container level: what is kept is copied byte for
//! byte, so pixels and animation frames are unchanged. Every parser checks its lengths and
//! refuses malformed input rather than guess.

mod gif;
mod jpeg;
mod png;
mod webp;

pub(crate) use gif::Gif;

use crate::{MediaError, MediaType};

/// The image without its metadata.
pub(crate) fn strip(media_type: MediaType, bytes: &[u8]) -> Result<Vec<u8>, MediaError> {
    match media_type {
        MediaType::Png => png::strip(bytes),
        MediaType::Jpeg => jpeg::strip(bytes),
        MediaType::Gif => gif::strip(bytes),
        MediaType::WebP => webp::strip(bytes),
    }
    .ok_or_else(|| MediaError::Undecodable(format!("malformed {media_type} container")))
}

/// `bytes[at..at + len]`, or `None` past the end.
fn slice(bytes: &[u8], at: usize, len: usize) -> Option<&[u8]> {
    bytes.get(at..at.checked_add(len)?)
}
