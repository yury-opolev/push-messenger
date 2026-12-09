use super::slice;

const VP8X_XMP: u8 = 0x04;
const VP8X_EXIF: u8 = 0x08;

/// Keeps only the `VP8X`, `ICCP`, `ANIM`, `ANMF`, `ALPH`, `VP8 ` and `VP8L` chunks, clears the
/// EXIF and XMP flags of VP8X and rewrites the RIFF size. Refuses a RIFF size that does not
/// match the input, a chunk walk that does not end exactly at the RIFF end, and a file left
/// without an image chunk.
pub(super) fn strip(bytes: &[u8]) -> Option<Vec<u8>> {
    if slice(bytes, 0, 4)? != b"RIFF" || slice(bytes, 8, 4)? != b"WEBP" {
        return None;
    }
    let riff_len =
        usize::try_from(u32::from_le_bytes(slice(bytes, 4, 4)?.try_into().ok()?)).ok()?;
    // The decoder ignores the RIFF size, so it must be checked here.
    if riff_len < 4 || riff_len.checked_add(8)? != bytes.len() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..12]);
    let mut has_image = false;
    let mut at = 12;
    while at < bytes.len() {
        let fourcc = slice(bytes, at, 4)?;
        let len = usize::try_from(u32::from_le_bytes(
            slice(bytes, at + 4, 4)?.try_into().ok()?,
        ))
        .ok()?;
        // Chunks are padded to an even length.
        let padded = len.checked_add(len & 1)?;
        let chunk = slice(bytes, at, padded.checked_add(8)?)?;
        match fourcc {
            b"VP8X" => {
                let mut chunk = chunk.to_vec();
                *chunk.get_mut(8)? &= !(VP8X_EXIF | VP8X_XMP);
                out.extend_from_slice(&chunk);
            }
            b"VP8 " | b"VP8L" | b"ANMF" => {
                has_image = true;
                out.extend_from_slice(chunk);
            }
            b"ICCP" | b"ANIM" | b"ALPH" => out.extend_from_slice(chunk),
            _ => {}
        }
        at += chunk.len();
    }
    if !has_image {
        return None;
    }
    let size = u32::try_from(out.len() - 8).ok()?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}
