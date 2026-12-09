use super::slice;

/// Keeps the header, the colour tables, the images and their graphic control extensions,
/// and the NETSCAPE2.0/ANIMEXTS1.0 loop extensions; drops comments, plain text and every
/// other application extension. Anything after the trailer is dropped.
pub(super) fn strip(bytes: &[u8]) -> Option<Vec<u8>> {
    let header = slice(bytes, 0, 13)?;
    if !header.starts_with(b"GIF87a") && !header.starts_with(b"GIF89a") {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(header);
    let mut at = 13;
    if let Some(len) = color_table(header[10]) {
        out.extend_from_slice(slice(bytes, at, len)?);
        at += len;
    }
    loop {
        match *bytes.get(at)? {
            0x3B => {
                out.push(0x3B);
                return Some(out);
            }
            0x2C => {
                let descriptor = slice(bytes, at, 10)?;
                let mut end = at + 10;
                if let Some(len) = color_table(descriptor[9]) {
                    end = end.checked_add(len)?;
                }
                // The LZW minimum code size, then the data sub-blocks.
                end = sub_blocks_end(bytes, end.checked_add(1)?)?;
                out.extend_from_slice(bytes.get(at..end)?);
                at = end;
            }
            0x21 => {
                let label = *bytes.get(at + 1)?;
                let end = sub_blocks_end(bytes, at + 2)?;
                let keep = match label {
                    0xF9 => true,
                    0xFF => {
                        let id = slice(bytes, at + 2, 12)?;
                        id == b"\x0bNETSCAPE2.0" || id == b"\x0bANIMEXTS1.0"
                    }
                    _ => false,
                };
                if keep {
                    out.extend_from_slice(bytes.get(at..end)?);
                }
                at = end;
            }
            _ => return None,
        }
    }
}

/// The size of the colour table a packed-fields byte announces, if any.
fn color_table(packed: u8) -> Option<usize> {
    (packed & 0x80 != 0).then(|| 3 << ((packed & 0x07) + 1))
}

/// The end of the sub-blocks starting at `at`, past their zero-length terminator.
fn sub_blocks_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let len = usize::from(*bytes.get(at)?);
        at = at.checked_add(1 + len)?;
        if len == 0 {
            return Some(at);
        }
        if at > bytes.len() {
            return None;
        }
    }
}
