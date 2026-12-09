use super::slice;

const VP8X_XMP: u8 = 0x04;
const VP8X_EXIF: u8 = 0x08;

/// Removes the EXIF and XMP chunks, clears their VP8X flags and rewrites the RIFF size.
/// Anything after the RIFF payload is dropped.
pub(super) fn strip(bytes: &[u8]) -> Option<Vec<u8>> {
    if slice(bytes, 0, 4)? != b"RIFF" || slice(bytes, 8, 4)? != b"WEBP" {
        return None;
    }
    let riff_len =
        usize::try_from(u32::from_le_bytes(slice(bytes, 4, 4)?.try_into().ok()?)).ok()?;
    let end = riff_len.checked_add(8)?;
    let body = bytes.get(..end)?;
    let mut out = Vec::with_capacity(end);
    out.extend_from_slice(&body[..12]);
    let mut at = 12;
    while at < end {
        let fourcc = slice(body, at, 4)?;
        let len =
            usize::try_from(u32::from_le_bytes(slice(body, at + 4, 4)?.try_into().ok()?)).ok()?;
        // Chunks are padded to an even length.
        let padded = len.checked_add(len & 1)?;
        let chunk = slice(body, at, padded.checked_add(8)?)?;
        match fourcc {
            b"EXIF" | b"XMP " => {}
            b"VP8X" => {
                let mut chunk = chunk.to_vec();
                *chunk.get_mut(8)? &= !(VP8X_EXIF | VP8X_XMP);
                out.extend_from_slice(&chunk);
            }
            _ => out.extend_from_slice(chunk),
        }
        at += chunk.len();
    }
    let size = u32::try_from(out.len() - 8).ok()?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}
