use crate::{Limits, MediaError, MediaType, sniff};

/// Reads the type and the dimensions from the header alone, without decoding a pixel, and
/// refuses an image over `limits.max_pixels` or with a side over `limits.max_side`.
pub fn probe(bytes: &[u8], limits: &Limits) -> Result<(MediaType, u32, u32), MediaError> {
    let media_type = sniff(bytes).ok_or(MediaError::UnsupportedType)?;
    let (width, height) = match media_type {
        MediaType::Png => png(bytes),
        MediaType::Jpeg => jpeg(bytes),
        MediaType::Gif => gif(bytes),
        MediaType::WebP => webp(bytes),
    }
    .ok_or_else(|| MediaError::Undecodable("no readable image header".into()))?;
    if width == 0 || height == 0 {
        return Err(MediaError::Undecodable("an empty image".into()));
    }
    check(width, height, limits)?;
    Ok((media_type, width, height))
}

/// Refuses dimensions over the limits.
pub(crate) fn check(width: u32, height: u32, limits: &Limits) -> Result<(), MediaError> {
    if width > limits.max_side
        || height > limits.max_side
        || u64::from(width) * u64::from(height) > limits.max_pixels
    {
        return Err(MediaError::TooManyPixels { width, height });
    }
    Ok(())
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(3)?)?;
    Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
}

/// The IHDR chunk is first, right after the signature.
fn png(bytes: &[u8]) -> Option<(u32, u32)> {
    if be32(bytes, 8)? != 13 || bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be32(bytes, 16)?, be32(bytes, 20)?))
}

/// The logical screen descriptor follows the 6-byte signature.
fn gif(bytes: &[u8]) -> Option<(u32, u32)> {
    Some((u32::from(le16(bytes, 6)?), u32::from(le16(bytes, 8)?)))
}

/// Walks the marker segments to the first start-of-frame.
fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            // Fill bytes before a marker.
            0xFF => at += 1,
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => at += 2,
            // End of image or start of scan before any frame header.
            0xD8..=0xDA => return None,
            _ => {
                let len = usize::from(be16(bytes, at + 2)?);
                if len < 2 {
                    return None;
                }
                let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                if is_sof {
                    // Precision, then height and width.
                    let height = be16(bytes, at + 5)?;
                    let width = be16(bytes, at + 7)?;
                    return Some((u32::from(width), u32::from(height)));
                }
                at = at.checked_add(2 + len)?;
            }
        }
    }
}

/// The first chunk is VP8 (lossy), VP8L (lossless) or VP8X (extended, with the canvas size).
fn webp(bytes: &[u8]) -> Option<(u32, u32)> {
    let data = 20;
    match bytes.get(12..16)? {
        b"VP8 " => {
            // A 3-byte frame tag, then the start code 9d 01 2a, then 14-bit sizes.
            if bytes.get(data + 3..data + 6)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width = le16(bytes, data + 6)? & 0x3FFF;
            let height = le16(bytes, data + 8)? & 0x3FFF;
            Some((u32::from(width), u32::from(height)))
        }
        b"VP8L" => {
            if *bytes.get(data)? != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes(bytes.get(data + 1..data + 5)?.try_into().ok()?);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => Some((le24(bytes, data + 4)? + 1, le24(bytes, data + 7)? + 1)),
        _ => None,
    }
}
