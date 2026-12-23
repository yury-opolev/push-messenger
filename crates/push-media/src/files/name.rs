//! Making an untrusted file name safe to show and to use as a path component.

use unicode_normalization::UnicodeNormalization;

/// The longest sanitized name, in bytes.
pub const MAX_FILE_NAME_BYTES: usize = 255;

const FALLBACK: &str = "file";
const RESERVED: &str = "<>:\"|?*";
/// The longest extension kept when a long name is cut.
const MAX_KEPT_EXTENSION_BYTES: usize = 32;
const MAX_DOWNLOAD_EXTENSION_BYTES: usize = 16;

/// Cleans a file name. The result is never empty, is at most [`MAX_FILE_NAME_BYTES`] bytes,
/// is NFC, and is one path component: the last of a path with `/` or `\` separators. It has
/// no control, bidi override or invisible characters, no Windows-reserved characters or
/// device names, and no leading or trailing blanks or trailing dots. The name is display
/// metadata only; it never decides the stored type. Cleaning a clean name changes nothing.
pub fn sanitize_file_name(raw: &str) -> String {
    let normal: String = raw.chars().filter(|&c| !is_removed(c)).nfc().collect();
    let component = normal
        .rsplit(['/', '\\'])
        .find(|part| !part.trim().is_empty());
    let replaced: String = component
        .unwrap_or_default()
        .chars()
        .map(|c| if RESERVED.contains(c) { '_' } else { c })
        .collect();
    let name = trim_edges(&replaced);
    if name.is_empty() {
        return FALLBACK.to_owned();
    }
    let cut = cut_to_limit(&avoid_device_name(name));
    let name = trim_edges(&cut);
    if name.is_empty() {
        FALLBACK.to_owned()
    } else {
        name.to_owned()
    }
}

fn trim_edges(name: &str) -> &str {
    name.trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

fn is_removed(c: char) -> bool {
    c.is_control()
        || matches!(
            u32::from(c),
            0x00AD | 0x061C | 0x180E | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F
            | 0xFEFF | 0xFFF9..=0xFFFB | 0xE0000..=0xE007F
        )
}

/// Windows cannot create files named `CON`, `NUL`, `COM1`… with any extension.
fn avoid_device_name(name: &str) -> String {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|digit| matches!(digit.as_bytes(), [b'1'..=b'9']))
    };
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
    {
        format!("_{name}")
    } else {
        name.to_owned()
    }
}

/// Cuts a name to [`MAX_FILE_NAME_BYTES`] on a character boundary, keeping a short extension.
fn cut_to_limit(name: &str) -> String {
    if name.len() <= MAX_FILE_NAME_BYTES {
        return name.to_owned();
    }
    let extension_at = name
        .rfind('.')
        .filter(|&at| at > 0 && name.len() - at <= MAX_KEPT_EXTENSION_BYTES);
    let (stem, extension) = name.split_at(extension_at.unwrap_or(name.len()));
    let budget = MAX_FILE_NAME_BYTES - extension.len();
    let end = (0..=budget)
        .rev()
        .find(|&at| stem.is_char_boundary(at))
        .unwrap_or(0);
    format!("{}{extension}", &stem[..end])
}

/// The name to send in `Content-Disposition` for a download: the cleaned name, ending in
/// `extension` (the one [`reconcile`](super::reconcile) returned) so that the stored type, not
/// the name the sender chose, decides what a desktop does with the file. `invoice.pdf.hta` with
/// `txt` becomes `invoice.pdf.hta.txt`. An empty or unusable extension becomes `bin`.
pub fn download_file_name(raw: &str, extension: &str) -> String {
    let usable = !extension.is_empty()
        && extension.len() <= MAX_DOWNLOAD_EXTENSION_BYTES
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric());
    let suffix = format!(
        ".{}",
        if usable { extension } else { "bin" }.to_ascii_lowercase()
    );
    let name = sanitize_file_name(raw);
    if name.len() > suffix.len() && name.to_ascii_lowercase().ends_with(&suffix) {
        name
    } else {
        sanitize_file_name(&format!("{name}{suffix}"))
    }
}
