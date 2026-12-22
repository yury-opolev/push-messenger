//! Magic numbers of binary file types. The input is untrusted and may be cut anywhere.

use super::zip_names;

struct Magic {
    offset: usize,
    bytes: &'static [u8],
    media_type: &'static str,
}

macro_rules! magic {
    ($offset:expr, $bytes:expr, $media_type:expr $(,)?) => {
        Magic {
            offset: $offset,
            bytes: $bytes,
            media_type: $media_type,
        }
    };
}

const TABLE: &[Magic] = &[
    magic!(0, b"%PDF-", "application/pdf"),
    magic!(0, b"\x89PNG\r\n\x1a\n", "image/png"),
    magic!(0, &[0xFF, 0xD8, 0xFF], "image/jpeg"),
    magic!(0, b"GIF87a", "image/gif"),
    magic!(0, b"GIF89a", "image/gif"),
    magic!(0, &[0x1F, 0x8B], "application/gzip"),
    magic!(
        0,
        &[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C],
        "application/x-7z-compressed",
    ),
    magic!(0, b"Rar!\x1a\x07", "application/vnd.rar"),
    magic!(4, b"1AY&SY", "application/x-bzip2"),
    magic!(0, &[0xFD, b'7', b'z', b'X', b'Z', 0], "application/x-xz"),
    magic!(0, &[0x28, 0xB5, 0x2F, 0xFD], "application/zstd"),
    magic!(257, b"ustar", "application/x-tar"),
    magic!(0, b"{\\rtf", "application/rtf"),
    magic!(0, b"OggS", "audio/ogg"),
    magic!(0, b"fLaC", "audio/flac"),
    magic!(0, &[0x7F, b'E', b'L', b'F'], "application/x-elf"),
    magic!(0, &[0xFE, 0xED, 0xFA, 0xCE], "application/x-mach-binary"),
    magic!(0, &[0xFE, 0xED, 0xFA, 0xCF], "application/x-mach-binary"),
    magic!(0, &[0xCE, 0xFA, 0xED, 0xFE], "application/x-mach-binary"),
    magic!(0, &[0xCF, 0xFA, 0xED, 0xFE], "application/x-mach-binary"),
    magic!(0, &[0xCA, 0xFE, 0xBA, 0xBE], "application/java-vm"),
    magic!(
        0,
        &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
        "application/x-ole-storage",
    ),
    magic!(0, b"MSCF", "application/vnd.ms-cab-compressed"),
    magic!(
        0,
        b"!<arch>\ndebian-binary",
        "application/vnd.debian.binary-package",
    ),
    magic!(0, &[0xED, 0xAB, 0xEE, 0xDB], "application/x-rpm"),
    magic!(0, b"#!", "text/x-shellscript"),
    magic!(0, b"PK\x03\x04", ""),
    magic!(0, b"PK\x05\x06", ""),
];

/// The type named by a magic number, or `None` when the bytes are not a known binary type.
pub(super) fn binary(head: &[u8]) -> Option<&'static str> {
    let found = TABLE.iter().find(|entry| {
        head.get(entry.offset..)
            .is_some_and(|rest| rest.starts_with(entry.bytes))
    });
    match found {
        Some(entry) if entry.media_type.is_empty() => Some(zip_names::classify(head)),
        Some(entry) => Some(entry.media_type),
        None => special(head),
    }
}

/// The types that a magic number alone does not tell: RIFF, ISO base media, EBML, PE, MP3.
fn special(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"RIFF") {
        riff(head)
    } else if head.get(4..8) == Some(b"ftyp") {
        Some(ftyp(head.get(8..12).unwrap_or_default()))
    } else if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some(ebml(head))
    } else if is_pe(head) {
        Some("application/vnd.microsoft.portable-executable")
    } else if is_mp3(head) {
        Some("audio/mpeg")
    } else {
        None
    }
}

fn riff(head: &[u8]) -> Option<&'static str> {
    match head.get(8..12)? {
        b"WEBP" => Some("image/webp"),
        b"WAVE" => Some("audio/wav"),
        b"AVI " => Some("video/x-msvideo"),
        _ => None,
    }
}

fn ftyp(brand: &[u8]) -> &'static str {
    match brand {
        b"qt  " => "video/quicktime",
        b"M4A " | b"M4B " => "audio/mp4",
        b"heic" | b"heix" | b"mif1" => "image/heic",
        b"avif" => "image/avif",
        [b'3', b'g', b'p', _] => "video/3gpp",
        _ => "video/mp4",
    }
}

/// WebM is a Matroska file whose DocType is `webm`, near the start.
fn ebml(head: &[u8]) -> &'static str {
    let doc_type = head.get(4..64.min(head.len())).unwrap_or_default();
    if doc_type.windows(4).any(|window| window == b"webm") {
        "video/webm"
    } else {
        "video/x-matroska"
    }
}

/// A DOS header whose `e_lfanew` points at the `PE\0\0` signature, or past the bytes seen.
fn is_pe(head: &[u8]) -> bool {
    if !head.starts_with(b"MZ") || head.len() < 0x40 {
        return false;
    }
    let offset = u32::from_le_bytes([head[0x3C], head[0x3D], head[0x3E], head[0x3F]]) as usize;
    match head.get(offset..offset.saturating_add(4)) {
        Some(signature) => signature == b"PE\0\0",
        None => offset != 0 && offset < 1 << 24,
    }
}

fn is_mp3(head: &[u8]) -> bool {
    if head.starts_with(b"ID3") {
        return head.len() >= 10
            && (2..=4).contains(&head[3])
            && head[6..10].iter().all(|byte| byte & 0x80 == 0);
    }
    match head {
        [0xFF, second, third, ..] => {
            let layer = (second >> 1) & 3;
            let version = (second >> 3) & 3;
            second & 0xE0 == 0xE0 && layer != 0 && version != 1 && third >> 4 != 0xF
        }
        _ => false,
    }
}
