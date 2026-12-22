//! The text that stands for a message's attachments where files cannot be shown (file
//! attachments design §1): clients without `CAPABILITY_FILE_ATTACHMENTS`, and the owner view.

use crate::v1::{Attachment, AttachmentKind};

/// The text for a message with images and files: the image label (`[image]` or
/// `[n images]`), then one `[file: name, size]` per file, then the caption, each part
/// separated by a space. An attachment of kind UNSPECIFIED counts as an image.
pub fn attachments_fallback_text(attachments: &[Attachment], caption: &[u8]) -> Vec<u8> {
    let images = attachments
        .iter()
        .filter(|attachment| attachment.kind() != AttachmentKind::File)
        .count();
    let mut parts: Vec<Vec<u8>> = Vec::new();
    match images {
        0 => {}
        1 => parts.push(b"[image]".to_vec()),
        n => parts.push(format!("[{n} images]").into_bytes()),
    }
    for file in attachments
        .iter()
        .filter(|attachment| attachment.kind() == AttachmentKind::File)
    {
        parts.push(file_label(&file.file_name, file.size).into_bytes());
    }
    if !caption.is_empty() {
        parts.push(caption.to_vec());
    }
    parts.join(&b' ')
}

/// `[file: name, size]`; control characters in the name become spaces, and invisible and
/// bidirectional formatting characters are dropped.
fn file_label(name: &str, size: u64) -> String {
    let name: String = name
        .chars()
        .filter(|&c| !is_invisible(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!("[file: {name}, {}]", format_size(size))
}

/// The characters that hide or reorder text without showing: zero-width marks, direction
/// marks and overrides, line and paragraph separators, invisible operators and the byte order mark.
fn is_invisible(c: char) -> bool {
    matches!(
        u32::from(c),
        0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xFEFF
    )
}

/// Sizes in decimal units: `512 B`, `1.5 KB`, `2.4 MB`, and `1 KB` for a round number.
fn format_size(size: u64) -> String {
    const KB: u64 = 1000;
    const MB: u64 = 1_000_000;
    let (unit, divisor) = match size {
        0..KB => return format!("{size} B"),
        KB..999_950 => ("KB", KB),
        _ => ("MB", MB),
    };
    // Tenths, rounded half up, in integers.
    let tenths = (u128::from(size) * 10 + u128::from(divisor / 2)) / u128::from(divisor);
    match tenths % 10 {
        0 => format!("{} {unit}", tenths / 10),
        fraction => format!("{}.{fraction} {unit}", tenths / 10),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> Attachment {
        Attachment {
            kind: AttachmentKind::File.into(),
            file_name: name.into(),
            size,
            ..Attachment::default()
        }
    }

    fn image() -> Attachment {
        Attachment {
            kind: AttachmentKind::Image.into(),
            ..Attachment::default()
        }
    }

    fn text(attachments: &[Attachment], caption: &[u8]) -> String {
        String::from_utf8(attachments_fallback_text(attachments, caption)).unwrap()
    }

    #[test]
    fn a_file_is_its_name_and_size() {
        assert_eq!(
            text(&[file("report.pdf", 2_400_000)], b""),
            "[file: report.pdf, 2.4 MB]"
        );
    }

    #[test]
    fn images_files_and_the_caption_are_in_that_order() {
        let attachments = [file("a.pdf", 1000), image(), image(), file("b.txt", 20)];
        assert_eq!(
            text(&attachments, b"see"),
            "[2 images] [file: a.pdf, 1 KB] [file: b.txt, 20 B] see"
        );
    }

    #[test]
    fn an_old_attachment_without_a_kind_is_an_image() {
        let old = Attachment::default();
        assert_eq!(text(&[old], b"hi"), "[image] hi");
        assert_eq!(text(&[], b"plain"), "plain");
    }

    #[test]
    fn sizes_use_decimal_units_with_one_decimal() {
        let cases = [
            (0, "0 B"),
            (999, "999 B"),
            (1_500, "1.5 KB"),
            (999_949, "999.9 KB"),
            (999_950, "1 MB"),
            (25_000_000, "25 MB"),
            (262_144_000, "262.1 MB"),
            (u64::MAX, "18446744073709.6 MB"),
        ];
        for (size, expected) in cases {
            assert_eq!(format_size(size), expected, "{size}");
        }
    }

    #[test]
    fn control_characters_in_a_name_cannot_break_the_line() {
        assert_eq!(text(&[file("a\nb.pdf", 1)], b""), "[file: a b.pdf, 1 B]");
    }

    #[test]
    fn bidi_and_invisible_characters_in_a_name_are_removed() {
        let name = "a\u{202E}fdp.exe\u{2028}b\u{200B}\u{FEFF}\u{2060}c";
        assert_eq!(text(&[file(name, 1)], b""), "[file: afdp.exebc, 1 B]");
    }
}
