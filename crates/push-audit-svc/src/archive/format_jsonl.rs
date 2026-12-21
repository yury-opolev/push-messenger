//! The archive format `jsonl`: one canonical record per line, compressed with zstd.

use std::io::Read;

use super::ArchiveError;

/// The zstd level: fast, and about as small as the higher levels for JSON lines.
const LEVEL: i32 = 3;

/// The largest text an object may expand to when it is read back. It bounds the memory a
/// damaged object can take.
pub const MAX_TEXT_BYTES: u64 = 1 << 30;

/// The JSON lines, compressed.
pub fn compress(text: &str) -> Result<Vec<u8>, ArchiveError> {
    zstd::encode_all(text.as_bytes(), LEVEL)
        .map_err(|error| ArchiveError::Invalid(error.to_string()))
}

/// The JSON lines of a compressed object. Text over [`MAX_TEXT_BYTES`] is refused.
pub fn decompress(bytes: &[u8]) -> Result<String, ArchiveError> {
    decompress_within(bytes, MAX_TEXT_BYTES)
}

fn decompress_within(bytes: &[u8], limit: u64) -> Result<String, ArchiveError> {
    let invalid = |reason: &dyn std::fmt::Display| ArchiveError::Invalid(reason.to_string());
    let decoder = zstd::Decoder::new(bytes).map_err(|error| invalid(&error))?;
    let mut text = Vec::new();
    decoder
        .take(limit + 1)
        .read_to_end(&mut text)
        .map_err(|error| invalid(&error))?;
    if text.len() as u64 > limit {
        return Err(invalid(&"the object expands past the size limit"));
    }
    String::from_utf8(text).map_err(|error| invalid(&error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_lines_compress_well_and_read_back_exactly() {
        let line = r#"{"actor":{"id":"0193d1a2-0000-7000-8000-000000000001","kind":"person"},"kind":"message.sent","payload":{"body":"hello \u0000 there"}}"#;
        let text: String = (0..2000).map(|seq| format!("{line}{seq}\n")).collect();

        let compressed = compress(&text).unwrap();

        assert!(
            compressed.len() * 10 < text.len(),
            "{} of {}",
            compressed.len(),
            text.len()
        );
        assert_eq!(decompress(&compressed).unwrap(), text);
    }

    #[test]
    fn bytes_that_are_not_zstd_or_not_text_are_refused() {
        assert!(decompress(b"not zstd").is_err());
        let not_text = zstd::encode_all(&[0xff, 0xfe][..], LEVEL).unwrap();
        assert!(decompress(&not_text).is_err());
    }

    #[test]
    fn text_past_the_limit_is_refused() {
        let compressed = compress("0123456789").unwrap();

        assert!(decompress_within(&compressed, 9).is_err());
        assert_eq!(decompress_within(&compressed, 10).unwrap(), "0123456789");
    }
}
