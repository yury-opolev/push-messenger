//! The one table of known file types: family, extensions and the admin group names.

use super::FileFamily::{
    self, Archive, Audio, Document, Executable, Image, Installer, Markup, Script, Text, Unknown,
    Video,
};

pub(super) const OCTET_STREAM: &str = "application/octet-stream";

pub(super) struct TypeInfo {
    pub media_type: &'static str,
    pub family: FileFamily,
    /// The first is the canonical extension.
    pub extensions: &'static [&'static str],
    pub groups: &'static [&'static str],
}

macro_rules! info {
    ($media_type:expr, $family:expr, $extensions:expr, $groups:expr $(,)?) => {
        TypeInfo {
            media_type: $media_type,
            family: $family,
            extensions: $extensions,
            groups: $groups,
        }
    };
}

pub(super) const TYPES: &[TypeInfo] = &[
    info!("application/pdf", Document, &["pdf"], &["pdf"]),
    info!("image/png", Image, &["png"], &["image"]),
    info!("image/jpeg", Image, &["jpg", "jpeg"], &["image"]),
    info!("image/gif", Image, &["gif"], &["image"]),
    info!("image/webp", Image, &["webp"], &["image"]),
    info!("image/heic", Image, &["heic"], &["image"]),
    info!("image/avif", Image, &["avif"], &["image"]),
    info!("image/svg+xml", Markup, &["svg"], &["svg"]),
    info!(
        "text/html",
        Markup,
        &["html", "htm", "xhtml", "xht", "shtml", "mht", "mhtml"],
        &["html"]
    ),
    info!("text/plain", Text, &["txt"], &["text"]),
    info!("text/markdown", Text, &["md", "markdown"], &["markdown"]),
    info!("text/csv", Text, &["csv"], &["csv"]),
    info!("text/x-log", Text, &["log"], &["log"]),
    info!("application/json", Text, &["json"], &["json"]),
    info!("application/xml", Text, &["xml"], &["xml"]),
    info!("application/rtf", Document, &["rtf"], &["office"]),
    info!(
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Document,
        &["docx"],
        &["office"],
    ),
    info!(
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Document,
        &["xlsx"],
        &["office"],
    ),
    info!(
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Document,
        &["pptx"],
        &["office"],
    ),
    info!(
        "application/vnd.oasis.opendocument.text",
        Document,
        &["odt"],
        &["opendocument"],
    ),
    info!(
        "application/vnd.oasis.opendocument.spreadsheet",
        Document,
        &["ods"],
        &["opendocument"],
    ),
    info!(
        "application/vnd.oasis.opendocument.presentation",
        Document,
        &["odp"],
        &["opendocument"],
    ),
    info!(
        "application/vnd.oasis.opendocument.graphics",
        Document,
        &["odg"],
        &["opendocument"],
    ),
    info!("application/zip", Archive, &["zip"], &["zip", "archive"]),
    info!(
        "application/gzip",
        Archive,
        &["gz", "tgz"],
        &["gzip", "archive"],
    ),
    info!("application/x-tar", Archive, &["tar"], &["tar", "archive"]),
    info!(
        "application/x-7z-compressed",
        Archive,
        &["7z"],
        &["7z", "archive"],
    ),
    info!("application/vnd.rar", Archive, &["rar"], &["archive"]),
    info!("application/x-bzip2", Archive, &["bz2"], &["archive"]),
    info!("application/x-xz", Archive, &["xz"], &["archive"]),
    info!("application/zstd", Archive, &["zst"], &["archive"]),
    info!("audio/mpeg", Audio, &["mp3"], &["audio"]),
    info!("audio/ogg", Audio, &["ogg", "oga"], &["audio"]),
    info!("audio/flac", Audio, &["flac"], &["audio"]),
    info!("audio/wav", Audio, &["wav"], &["audio"]),
    info!("audio/mp4", Audio, &["m4a"], &["audio"]),
    info!("video/mp4", Video, &["mp4", "m4v"], &["video"]),
    info!("video/quicktime", Video, &["mov"], &["video"]),
    info!("video/webm", Video, &["webm"], &["video"]),
    info!("video/x-matroska", Video, &["mkv"], &["video"]),
    info!("video/x-msvideo", Video, &["avi"], &["video"]),
    info!("video/3gpp", Video, &["3gp"], &["video"]),
    info!(
        "application/vnd.microsoft.portable-executable",
        Executable,
        &["exe", "dll", "scr"],
        &["executables"],
    ),
    info!(
        "application/x-elf",
        Executable,
        &["elf", "so"],
        &["executables"],
    ),
    info!(
        "application/x-mach-binary",
        Executable,
        &["dylib"],
        &["executables"],
    ),
    info!(
        "application/java-vm",
        Executable,
        &["class"],
        &["executables"],
    ),
    info!(
        "application/java-archive",
        Executable,
        &["jar"],
        &["executables"],
    ),
    info!("text/x-shellscript", Script, &["sh"], &["scripts"]),
    info!("application/x-bat", Script, &["bat", "cmd"], &["scripts"]),
    info!(
        "text/x-powershell",
        Script,
        &["ps1", "psm1", "psd1", "ps1xml"],
        &["scripts"]
    ),
    info!("text/vbscript", Script, &["vbs"], &["scripts"]),
    info!("text/javascript", Script, &["js"], &["scripts"]),
    info!("application/hta", Script, &["hta"], &["scripts"]),
    info!(
        "application/x-ms-script",
        Script,
        &["wsf", "wsh", "wsc", "sct", "jse", "vbe"],
        &["scripts"]
    ),
    info!("application/x-registry", Script, &["reg"], &["scripts"]),
    info!("text/x-python", Script, &["py", "pyw"], &["scripts"]),
    // Files that a desktop opens as a launcher, a shortcut or a setup description.
    info!(
        "application/x-launcher",
        Script,
        &[
            "url", "scf", "inf", "desktop", "command", "lnk", "webloc", "pif", "msc"
        ],
        &["scripts"]
    ),
    // Legacy Office files share this container with MSI installers; bytes cannot tell them
    // apart, so the type is refused with the installers.
    info!(
        "application/x-ole-storage",
        Installer,
        &["msi", "doc", "xls", "ppt"],
        &["installers"],
    ),
    info!(
        "application/vnd.android.package-archive",
        Installer,
        &["apk"],
        &["installers"],
    ),
    info!(
        "application/vnd.ms-appx",
        Installer,
        &["appx", "msix"],
        &["installers"],
    ),
    info!(
        "application/vnd.ms-cab-compressed",
        Installer,
        &["cab"],
        &["installers"],
    ),
    info!(
        "application/vnd.debian.binary-package",
        Installer,
        &["deb"],
        &["installers"],
    ),
    info!("application/x-rpm", Installer, &["rpm"], &["installers"]),
    info!(OCTET_STREAM, Unknown, &[], &[]),
];

pub(super) fn lookup(media_type: &str) -> Option<&'static TypeInfo> {
    TYPES.iter().find(|entry| entry.media_type == media_type)
}

pub(super) fn for_extension(extension: &str) -> Option<&'static TypeInfo> {
    TYPES
        .iter()
        .find(|entry| entry.extensions.contains(&extension))
}

pub(super) fn is_group(name: &str) -> bool {
    TYPES.iter().any(|entry| entry.groups.contains(&name))
}

pub(super) fn members(group: &str) -> impl Iterator<Item = &'static str> + '_ {
    TYPES
        .iter()
        .filter(move |entry| entry.groups.contains(&group))
        .map(|entry| entry.media_type)
}

/// Every group name an admin may list, sorted and without repeats.
pub(super) fn names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = TYPES
        .iter()
        .flat_map(|entry| entry.groups.iter().copied())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}
