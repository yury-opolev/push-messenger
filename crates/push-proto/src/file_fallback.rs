//! The text that stands for a message's attachments where files cannot be shown (file
//! attachments design §1): clients without `CAPABILITY_FILE_ATTACHMENTS`, and the owner view.

use crate::v1::{Attachment, AttachmentKind, ScanState};

/// The text for a message with images and files: the image label (`[image]` or
/// `[n images]`), one `[image blocked]` per image a scan quarantined, then one
/// `[file: name, size]` per file (`[file blocked: name]` for a quarantined one), then the
/// caption, each part separated by a space. An attachment of kind UNSPECIFIED counts as an
/// image.
pub fn attachments_fallback_text(attachments: &[Attachment], caption: &[u8]) -> Vec<u8> {
    let (files, images): (Vec<_>, Vec<_>) = attachments
        .iter()
        .partition(|attachment| attachment.kind() == AttachmentKind::File);
    let (blocked, shown): (Vec<_>, Vec<_>) =
        images.into_iter().partition(|image| is_blocked(image));
    let mut parts: Vec<Vec<u8>> = Vec::new();
    match shown.len() {
        0 => {}
        1 => parts.push(b"[image]".to_vec()),
        n => parts.push(format!("[{n} images]").into_bytes()),
    }
    parts.extend(blocked.iter().map(|_| b"[image blocked]".to_vec()));
    parts.extend(files.into_iter().map(|file| file_label(file).into_bytes()));
    if !caption.is_empty() {
        parts.push(caption.to_vec());
    }
    parts.join(&b' ')
}

fn is_blocked(attachment: &Attachment) -> bool {
    attachment.scan_state() == ScanState::Quarantined
}

/// `[file: name, size]`, or `[file blocked: name]` once a scan quarantined it; control
/// characters in the name become spaces, and invisible and bidirectional formatting
/// characters are dropped.
fn file_label(file: &Attachment) -> String {
    let name: String = file
        .file_name
        .chars()
        .filter(|&c| !is_invisible(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if is_blocked(file) {
        return format!("[file blocked: {name}]");
    }
    format!("[file: {name}, {}]", format_size(file.size))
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

    fn quarantined(attachment: Attachment) -> Attachment {
        Attachment {
            scan_state: ScanState::Quarantined.into(),
            ..attachment
        }
    }

    #[test]
    fn a_blocked_file_says_so_and_keeps_its_name_but_not_its_size() {
        assert_eq!(
            text(&[quarantined(file("virus.pdf", 2_400_000))], b"see"),
            "[file blocked: virus.pdf] see"
        );
    }

    #[test]
    fn a_blocked_image_is_not_counted_among_the_images() {
        let attachments = [image(), quarantined(image()), file("a.pdf", 1000)];
        assert_eq!(
            text(&attachments, b""),
            "[image] [image blocked] [file: a.pdf, 1 KB]"
        );
    }

    #[test]
    fn a_file_still_in_its_scan_reads_as_any_other_file() {
        let pending = Attachment {
            scan_state: ScanState::Pending.into(),
            ..file("a.pdf", 1000)
        };
        assert_eq!(text(&[pending], b""), "[file: a.pdf, 1 KB]");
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
