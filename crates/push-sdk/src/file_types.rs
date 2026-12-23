//! The extension a received file is saved under. The server decided the file's type from its
//! bytes; the sender's extension is kept only when it fits that type, as `push_media::files`
//! (the server's table) does for a download. A test holds the two in step.

const MAX_EXTENSION_BYTES: usize = 16;

/// Extensions outside the table that plain text may keep.
const SAFE_TEXT_EXTENSIONS: &str =
    "txt text yaml yml ini toml conf cfg tsv properties srt vtt diff patch rst";

/// Each known type on a line: its media type, `text` or `data`, and its extensions (the first is
/// the usual one).
const TABLE: &str = "\
application/pdf data pdf\n\
image/png data png\n\
image/jpeg data jpg jpeg\n\
image/gif data gif\n\
image/webp data webp\n\
image/heic data heic\n\
image/avif data avif\n\
image/svg+xml data svg\n\
text/html data html htm xhtml xht shtml mht mhtml\n\
text/plain text txt\n\
text/markdown text md markdown\n\
text/csv text csv\n\
text/x-log text log\n\
application/json text json\n\
application/xml text xml\n\
application/rtf data rtf\n\
application/vnd.openxmlformats-officedocument.wordprocessingml.document data docx\n\
application/vnd.openxmlformats-officedocument.spreadsheetml.sheet data xlsx\n\
application/vnd.openxmlformats-officedocument.presentationml.presentation data pptx\n\
application/vnd.oasis.opendocument.text data odt\n\
application/vnd.oasis.opendocument.spreadsheet data ods\n\
application/vnd.oasis.opendocument.presentation data odp\n\
application/vnd.oasis.opendocument.graphics data odg\n\
application/zip data zip\n\
application/gzip data gz tgz\n\
application/x-tar data tar\n\
application/x-7z-compressed data 7z\n\
application/vnd.rar data rar\n\
application/x-bzip2 data bz2\n\
application/x-xz data xz\n\
application/zstd data zst\n\
audio/mpeg data mp3\n\
audio/ogg data ogg oga\n\
audio/flac data flac\n\
audio/wav data wav\n\
audio/mp4 data m4a\n\
video/mp4 data mp4 m4v\n\
video/quicktime data mov\n\
video/webm data webm\n\
video/x-matroska data mkv\n\
video/x-msvideo data avi\n\
video/3gpp data 3gp\n\
application/vnd.microsoft.portable-executable data exe dll scr\n\
application/x-elf data elf so\n\
application/x-mach-binary data dylib\n\
application/java-vm data class\n\
application/java-archive data jar\n\
text/x-shellscript data sh\n\
application/x-bat data bat cmd\n\
text/x-powershell data ps1 psm1 psd1 ps1xml\n\
text/vbscript data vbs\n\
text/javascript data js\n\
application/hta data hta\n\
application/x-ms-script data wsf wsh wsc sct jse vbe\n\
application/x-registry data reg\n\
text/x-python data py pyw\n\
application/x-launcher data url scf inf desktop command lnk webloc pif msc\n\
application/x-ole-storage data msi doc xls ppt\n\
application/vnd.android.package-archive data apk\n\
application/vnd.ms-appx data appx msix\n\
application/vnd.ms-cab-compressed data cab\n\
application/vnd.debian.binary-package data deb\n\
application/x-rpm data rpm";

/// A known type: its media type, whether it is text, and its extensions.
pub(crate) fn types() -> impl Iterator<Item = (&'static str, bool, Vec<&'static str>)> {
    TABLE.lines().map(|line| {
        let mut words = line.split(' ');
        let media_type = words.next().unwrap_or_default();
        let text = words.next() == Some("text");
        (media_type, text, words.collect())
    })
}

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
    let current = types().find(|(known, ..)| *known == media_type);
    let is_text = current.as_ref().is_some_and(|(_, text, _)| *text);
    let by_extension = types().find(|(_, _, extensions)| extensions.contains(&extension.as_str()));
    let fits = match by_extension {
        Some((known, text, _)) => known == media_type || (is_text && text),
        None => {
            is_text
                && SAFE_TEXT_EXTENSIONS
                    .split(' ')
                    .any(|safe| safe == extension)
        }
    };
    if fits {
        return extension;
    }
    let usual = current.and_then(|(_, _, extensions)| extensions.first().copied());
    usual.unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_are_kept_or_replaced_as_the_server_does() {
        let extra = ",bin,yaml,weird,a b,waytoolongextension1234,DOCM".split(',');
        let names = types()
            .flat_map(|(_, _, extensions)| extensions)
            .chain(SAFE_TEXT_EXTENSIONS.split(' '))
            .chain(extra);
        let names: Vec<_> = names.collect();
        let known = types()
            .map(|(media_type, ..)| media_type)
            .chain(["application/octet-stream", "application/x-unknown"]);
        for media_type in known {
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
