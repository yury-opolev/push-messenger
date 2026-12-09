use super::slice;

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The critical chunks and the ancillary chunks that affect rendering or animation.
const KEEP: [&[u8; 4]; 14] = [
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT",
    b"pHYs", b"acTL", b"fcTL", b"fdAT",
];

/// Keeps the allowlisted chunks, up to and including IEND; anything after IEND is dropped.
pub(super) fn strip(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(SIGNATURE) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIGNATURE);
    let mut at = SIGNATURE.len();
    loop {
        let len =
            usize::try_from(u32::from_be_bytes(slice(bytes, at, 4)?.try_into().ok()?)).ok()?;
        let kind = slice(bytes, at + 4, 4)?;
        // Length, type, data and CRC.
        let chunk = slice(bytes, at, len.checked_add(12)?)?;
        if KEEP.iter().any(|keep| keep.as_slice() == kind) {
            out.extend_from_slice(chunk);
        }
        at += chunk.len();
        if kind == b"IEND" {
            return Some(out);
        }
    }
}
