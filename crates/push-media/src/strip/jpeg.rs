use super::slice;

/// Copies the marker segments but APPn other than JFIF (APP0), ICC (APP2) and Adobe (APP14),
/// and COM; a JFIF APP0 loses its embedded thumbnail. The entropy-coded data is copied as is.
/// Anything after EOI is dropped.
pub(super) fn strip(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            // A fill byte before the marker.
            0xFF => at += 1,
            0xD9 => {
                out.extend_from_slice(&[0xFF, 0xD9]);
                return Some(out);
            }
            0x01 | 0xD0..=0xD7 => {
                out.extend_from_slice(&[0xFF, marker]);
                at += 2;
            }
            0xD8 => return None,
            _ => {
                let len = usize::from(u16::from_be_bytes(
                    slice(bytes, at + 2, 2)?.try_into().ok()?,
                ));
                if len < 2 {
                    return None;
                }
                let segment = slice(bytes, at, len + 2)?;
                let payload = &segment[4..];
                if marker == 0xE0 {
                    if let Some(header) = jfif_header(payload) {
                        out.extend_from_slice(&[0xFF, 0xE0, 0, 16]);
                        out.extend_from_slice(header);
                        out.extend_from_slice(&[0, 0]);
                    }
                } else if keep(marker, payload) {
                    out.extend_from_slice(segment);
                }
                at += segment.len();
                if marker == 0xDA {
                    let end = scan_end(bytes, at)?;
                    out.extend_from_slice(&bytes[at..end]);
                    at = end;
                }
            }
        }
    }
}

/// The JFIF identifier, version, units and density of a JFIF APP0 payload, without the
/// thumbnail size and the embedded thumbnail that follow.
fn jfif_header(payload: &[u8]) -> Option<&[u8]> {
    payload.starts_with(b"JFIF\0").then(|| payload.get(..12))?
}

fn keep(marker: u8, payload: &[u8]) -> bool {
    match marker {
        0xE2 => payload.starts_with(b"ICC_PROFILE\0"),
        0xEE => payload.starts_with(b"Adobe"),
        0xE1..=0xEF | 0xFE => false,
        _ => true,
    }
}

/// The end of the entropy-coded data that starts at `at`: the next marker that is neither a
/// stuffed zero nor a restart marker.
fn scan_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        at += bytes.get(at..)?.iter().position(|&b| b == 0xFF)?;
        match *bytes.get(at + 1)? {
            0x00 | 0xD0..=0xD7 => at += 2,
            _ => return Some(at),
        }
    }
}
