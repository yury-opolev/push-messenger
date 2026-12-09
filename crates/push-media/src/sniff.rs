use crate::MediaType;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Recognises the image type from its magic number alone; never from a declared type or a
/// file name. Anything but PNG, JPEG, GIF and WebP (SVG, HTML, BMP…) is `None`.
pub fn sniff(bytes: &[u8]) -> Option<MediaType> {
    if bytes.starts_with(PNG) {
        Some(MediaType::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(MediaType::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(MediaType::Gif)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(MediaType::WebP)
    } else {
        None
    }
}
