//! Keeping a declared type or a file extension only when it agrees with the detected type.

use super::groups::{self, OCTET_STREAM};
use super::{Detected, FileFamily};

/// The longest extension taken from a name.
const MAX_EXTENSION_BYTES: usize = 16;
/// Text types that bytes cannot tell from plain text; a declaration may refine to these.
const REFINED_TEXT: [&str; 3] = ["text/markdown", "text/csv", "text/x-log"];
/// Extensions outside the type table that plain text may keep: data and settings files that
/// nothing runs or renders. Any other unknown extension is replaced, because a desktop may
/// open it with a script host or a browser.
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

/// The media type and extension to store: the detected type wins. A declared type or an
/// extension changes the result only for plain text, which may be refined to Markdown, CSV or
/// a log when both agree, or to a script when the extension says so. The extension returned
/// is the given one when it fits the type, else the type's usual one (empty when it has none).
pub fn reconcile(
    detected: Detected,
    declared_type: Option<&str>,
    extension: Option<&str>,
) -> (&'static str, String) {
    let extension = clean_extension(extension.unwrap_or_default());
    let declared = declared_type
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase());
    let media_type = refine(detected, declared.as_deref(), &extension);
    let extension = kept_extension(media_type, extension);
    (media_type, extension)
}

/// The type [`reconcile`] stores, as a [`Detected`], for the policy to decide on.
pub fn reconciled(
    detected: Detected,
    declared_type: Option<&str>,
    extension: Option<&str>,
) -> Detected {
    let (media_type, _) = reconcile(detected, declared_type, extension);
    Detected::of(media_type)
}

/// The extension to download a stored file under: the one in its name when it fits
/// `media_type`, else the type's usual one (empty when it has none). The same rule as
/// [`reconcile`], for a file whose type was decided at upload.
pub fn stored_extension(media_type: &str, name: &str) -> String {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    kept_extension(media_type, clean_extension(extension))
}

fn clean_extension(raw: &str) -> String {
    let extension = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    let valid = extension.len() <= MAX_EXTENSION_BYTES
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if valid { extension } else { String::new() }
}

fn refine(detected: Detected, declared: Option<&str>, extension: &str) -> &'static str {
    let plain = detected.media_type;
    if plain != "text/plain" {
        return plain;
    }
    let by_extension = groups::for_extension(extension);
    if let Some(script) = by_extension.filter(|info| info.family == FileFamily::Script) {
        return script.media_type;
    }
    let from_extension = by_extension
        .map(|info| info.media_type)
        .filter(|t| REFINED_TEXT.contains(t));
    let from_declared = REFINED_TEXT.into_iter().find(|t| Some(*t) == declared);
    let declared_is_neutral = matches!(declared, None | Some("text/plain" | OCTET_STREAM));
    match (from_extension, from_declared) {
        (Some(a), Some(b)) if a == b => a,
        (Some(a), None) if declared_is_neutral => a,
        (None, Some(b)) if extension.is_empty() => b,
        _ => plain,
    }
}

fn kept_extension(media_type: &str, extension: String) -> String {
    let current = groups::lookup(media_type);
    let is_text = current.is_some_and(|info| info.family == FileFamily::Text);
    let fits = match groups::for_extension(&extension) {
        Some(info) => info.media_type == media_type || (is_text && info.family == FileFamily::Text),
        None => is_text && SAFE_TEXT_EXTENSIONS.contains(&extension.as_str()),
    };
    if fits {
        extension
    } else {
        current
            .and_then(|info| info.extensions.first())
            .copied()
            .unwrap_or_default()
            .to_owned()
    }
}
