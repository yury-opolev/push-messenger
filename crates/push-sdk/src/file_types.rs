//! The extension a received file is saved under. The server decided the file's type from its
//! bytes; the sender's extension is kept only when it fits that type, as `push_media::files`
//! (the server's table) does for a download. A test holds the two in step.

/// A known type: its media type, whether it is text, and its extensions (the first is usual).
pub(crate) struct KnownType {
    pub(crate) media_type: &'static str,
    pub(crate) text: bool,
    pub(crate) extensions: &'static [&'static str],
}

const fn known(
    media_type: &'static str,
    text: bool,
    extensions: &'static [&'static str],
) -> KnownType {
    KnownType {
        media_type,
        text,
        extensions,
    }
}

const MAX_EXTENSION_BYTES: usize = 16;

/// Extensions outside the table that plain text may keep.
const SAFE_TEXT_EXTENSIONS: [&str; 15] = [
    "txt",
    "text",
    "yaml",
    "yml",
    "ini",
    "toml",
    "conf",
    "cfg",
    "tsv",
    "properties",
    "srt",
    "vtt",
    "diff",
    "patch",
    "rst",
];

pub(crate) const TYPES: &[KnownType] = &[
    known("application/pdf", false, &["pdf"]),
    known("image/png", false, &["png"]),
    known("image/jpeg", false, &["jpg", "jpeg"]),
    known("image/gif", false, &["gif"]),
    known("image/webp", false, &["webp"]),
    known("image/heic", false, &["heic"]),
    known("image/avif", false, &["avif"]),
    known("image/svg+xml", false, &["svg"]),
    known(
        "text/html",
        false,
        &["html", "htm", "xhtml", "xht", "shtml", "mht", "mhtml"],
    ),
    known("text/plain", true, &["txt"]),
    known("text/markdown", true, &["md", "markdown"]),
    known("text/csv", true, &["csv"]),
    known("text/x-log", true, &["log"]),
    known("application/json", true, &["json"]),
    known("application/xml", true, &["xml"]),
    known("application/rtf", false, &["rtf"]),
    known(
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        false,
        &["docx"],
    ),
    known(
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        false,
        &["xlsx"],
    ),
    known(
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        false,
        &["pptx"],
    ),
    known("application/vnd.oasis.opendocument.text", false, &["odt"]),
    known(
        "application/vnd.oasis.opendocument.spreadsheet",
        false,
        &["ods"],
    ),
    known(
        "application/vnd.oasis.opendocument.presentation",
        false,
        &["odp"],
    ),
    known(
        "application/vnd.oasis.opendocument.graphics",
        false,
        &["odg"],
    ),
    known("application/zip", false, &["zip"]),
    known("application/gzip", false, &["gz", "tgz"]),
    known("application/x-tar", false, &["tar"]),
    known("application/x-7z-compressed", false, &["7z"]),
    known("application/vnd.rar", false, &["rar"]),
    known("application/x-bzip2", false, &["bz2"]),
    known("application/x-xz", false, &["xz"]),
    known("application/zstd", false, &["zst"]),
    known("audio/mpeg", false, &["mp3"]),
    known("audio/ogg", false, &["ogg", "oga"]),
    known("audio/flac", false, &["flac"]),
    known("audio/wav", false, &["wav"]),
    known("audio/mp4", false, &["m4a"]),
    known("video/mp4", false, &["mp4", "m4v"]),
    known("video/quicktime", false, &["mov"]),
    known("video/webm", false, &["webm"]),
    known("video/x-matroska", false, &["mkv"]),
    known("video/x-msvideo", false, &["avi"]),
    known("video/3gpp", false, &["3gp"]),
    known(
        "application/vnd.microsoft.portable-executable",
        false,
        &["exe", "dll", "scr"],
    ),
    known("application/x-elf", false, &["elf", "so"]),
    known("application/x-mach-binary", false, &["dylib"]),
    known("application/java-vm", false, &["class"]),
    known("application/java-archive", false, &["jar"]),
    known("text/x-shellscript", false, &["sh"]),
    known("application/x-bat", false, &["bat", "cmd"]),
    known(
        "text/x-powershell",
        false,
        &["ps1", "psm1", "psd1", "ps1xml"],
    ),
    known("text/vbscript", false, &["vbs"]),
    known("text/javascript", false, &["js"]),
    known("application/hta", false, &["hta"]),
    known(
        "application/x-ms-script",
        false,
        &["wsf", "wsh", "wsc", "sct", "jse", "vbe"],
    ),
    known("application/x-registry", false, &["reg"]),
    known("text/x-python", false, &["py", "pyw"]),
    known(
        "application/x-launcher",
        false,
        &[
            "url", "scf", "inf", "desktop", "command", "lnk", "webloc", "pif", "msc",
        ],
    ),
    known(
        "application/x-ole-storage",
        false,
        &["msi", "doc", "xls", "ppt"],
    ),
    known("application/vnd.android.package-archive", false, &["apk"]),
    known("application/vnd.ms-appx", false, &["appx", "msix"]),
    known("application/vnd.ms-cab-compressed", false, &["cab"]),
    known("application/vnd.debian.binary-package", false, &["deb"]),
    known("application/x-rpm", false, &["rpm"]),
];

fn clean_extension(raw: &str) -> String {
    let extension = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    let valid = extension.len() <= MAX_EXTENSION_BYTES
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if valid { extension } else { String::new() }
}

/// The extension a file of `media_type` is saved under: the one in its name when it fits the
/// type, else the type's usual one (empty when it has none).
pub(crate) fn stored_extension(media_type: &str, name: &str) -> String {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    let extension = clean_extension(extension);
    let current = TYPES.iter().find(|entry| entry.media_type == media_type);
    let is_text = current.is_some_and(|entry| entry.text);
    let by_extension = TYPES
        .iter()
        .find(|entry| entry.extensions.contains(&extension.as_str()));
    let fits = match by_extension {
        Some(entry) => entry.media_type == media_type || (is_text && entry.text),
        None => is_text && SAFE_TEXT_EXTENSIONS.contains(&extension.as_str()),
    };
    if fits {
        return extension;
    }
    let usual = current.and_then(|entry| entry.extensions.first());
    usual.copied().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_are_kept_or_replaced_as_the_server_does() {
        let extra = [
            "",
            "bin",
            "yaml",
            "weird",
            "a b",
            "waytoolongextension1234",
            "DOCM",
        ];
        let names = TYPES
            .iter()
            .flat_map(|entry| entry.extensions.iter().copied())
            .chain(SAFE_TEXT_EXTENSIONS)
            .chain(extra);
        let names: Vec<_> = names.collect();
        let types = TYPES
            .iter()
            .map(|entry| entry.media_type)
            .chain(["application/octet-stream", "application/x-unknown"]);
        for media_type in types {
            for extension in &names {
                let name = format!("report.{extension}");
                assert_eq!(
                    stored_extension(media_type, &name),
                    push_media::files::stored_extension(media_type, &name),
                    "{media_type} {name}"
                );
            }
            assert_eq!(
                stored_extension(media_type, "noextension"),
                push_media::files::stored_extension(media_type, "noextension")
            );
        }
    }
}
