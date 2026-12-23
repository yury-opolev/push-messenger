//! File names the SDK sends and writes to disk. The rules are those of `push_media::files`
//! (the server's sanitizer): NFC, one path component, no control or bidi characters, no
//! Windows-reserved names, at most 255 bytes. A test holds the two in step.

use unicode_normalization::UnicodeNormalization;

/// The longest sanitized name, in bytes.
pub(crate) const MAX_FILE_NAME_BYTES: usize = 255;

const FALLBACK: &str = "file";
const RESERVED: &str = "<>:\"|?*";
const MAX_KEPT_EXTENSION_BYTES: usize = 32;
const MAX_DOWNLOAD_EXTENSION_BYTES: usize = 16;

/// Cleans a file name; never empty. Cleaning a clean name changes nothing.
pub(crate) fn sanitize_file_name(raw: &str) -> String {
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

/// The name for a file written to disk: the cleaned name ending in `extension`, as the
/// server's download name does. An empty or unusable extension becomes `bin`.
pub(crate) fn download_file_name(raw: &str, extension: &str) -> String {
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

/// The name to write a received file under: cleaned, and ending in the extension it
/// already has (or `bin`), never a name that picks a different type than its own.
pub(crate) fn disk_name(raw: &str) -> String {
    let name = sanitize_file_name(raw);
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    download_file_name(&name, extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 14] = [
        "report.pdf",
        "../../etc/passwd",
        "C:\\dir\\evil.exe",
        "  spaced name .txt  ",
        "con.txt",
        "LPT1",
        "a\u{202e}fdp.exe",
        "e\u{301}.txt",
        "bad:name?.md",
        "",
        "...",
        "invoice.pdf.hta",
        "archive.tar.gz",
        "tab\tname\u{0}.csv",
    ];

    #[test]
    fn names_are_cleaned_as_the_servers_are() {
        let long = format!("{}.docx", "x".repeat(400));
        let multibyte = "é".repeat(200);
        for name in NAMES.into_iter().chain([long.as_str(), multibyte.as_str()]) {
            assert_eq!(
                sanitize_file_name(name),
                push_media::files::sanitize_file_name(name),
                "{name:?}"
            );
            for extension in ["pdf", "", "txt", "waytoolongextension1234", "a b"] {
                assert_eq!(
                    download_file_name(name, extension),
                    push_media::files::download_file_name(name, extension),
                    "{name:?} {extension:?}"
                );
            }
        }
    }

    #[test]
    fn a_name_written_to_disk_is_one_safe_component_with_an_extension() {
        assert_eq!(disk_name("../../etc/passwd"), "passwd.bin");
        assert_eq!(disk_name("report.pdf"), "report.pdf");
        assert_eq!(disk_name("a\u{202e}fdp.exe"), "afdp.exe");
        assert_eq!(disk_name("con.txt"), "_con.txt");
        assert!(disk_name(&"y".repeat(900)).len() <= MAX_FILE_NAME_BYTES);
    }
}
