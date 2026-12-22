//! Where an export may be written: a target the operator allowed, or a child of one.
//!
//! The target is named by a local directory or by `blob://<account>/<container>[/<prefix>]`.
//! Both forms are compared segment by segment, so `/var/x-evil` is not under `/var/x`. A path
//! with dot segments, a query, a fragment or credentials is malformed. Other clouds are
//! refused. So is any target inside the archive or the staging area, which an export must
//! never write to. This module only compares names and opens nothing.

use std::path::PathBuf;

/// Why a target is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TargetError {
    #[error("the target is not under an allowed export target")]
    NotAllowed,
    #[error("only local directories and Azure Blob targets are supported")]
    Unsupported,
    #[error("the target is not a valid directory or blob URL")]
    Malformed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Local,
    Azure,
}

/// A target as its kind, its account, and its path segments.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    kind: Kind,
    /// The storage account of an Azure target. Empty for a local directory.
    account: String,
    segments: Vec<String>,
}

impl Place {
    fn contains(&self, other: &Place) -> bool {
        self.kind == other.kind
            && self.account == other.account
            && other.segments.starts_with(&self.segments)
    }
}

/// A target that passed [`resolve`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetUrl {
    place: Place,
}

impl TargetUrl {
    /// The target as the access record and the report show it.
    pub fn shown(&self) -> String {
        let path = self.place.segments.join("/");
        match self.place.kind {
            Kind::Azure => format!("blob://{}/{path}", self.place.account),
            Kind::Local if is_drive(&self.place.segments[0]) => path,
            Kind::Local => format!("/{path}"),
        }
    }

    /// The URL that `sink::open` takes.
    pub fn open_url(&self) -> String {
        let (base, segments) = match self.place.kind {
            Kind::Local => ("file:///".to_string(), &self.place.segments),
            Kind::Azure => (
                format!("https://{}.blob.core.windows.net/", self.place.account),
                &self.place.segments,
            ),
        };
        let mut url = url::Url::parse(&base).expect("a fixed base URL is valid");
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
            if self.place.kind == Kind::Local {
                path.push("");
            }
        }
        url.to_string()
    }

    /// The directory of a local target.
    pub fn local_path(&self) -> Option<PathBuf> {
        (self.place.kind == Kind::Local).then(|| PathBuf::from(self.shown()))
    }
}

/// Resolves `requested` against `allowed`, and refuses it inside any of `forbidden`. Entries
/// of either list that cannot be read name nothing.
pub fn resolve(
    requested: &str,
    allowed: &[String],
    forbidden: &[&str],
) -> Result<TargetUrl, TargetError> {
    let place = parse(requested)?;
    let named = |entries: &mut dyn Iterator<Item = &str>| {
        entries
            .filter_map(|entry| parse(entry).ok())
            .collect::<Vec<_>>()
    };
    let inside_store = named(&mut forbidden.iter().copied())
        .iter()
        .any(|store| store.contains(&place));
    let permitted = named(&mut allowed.iter().map(String::as_str))
        .iter()
        .any(|entry| entry.contains(&place));
    if inside_store || !permitted {
        return Err(TargetError::NotAllowed);
    }
    Ok(TargetUrl { place })
}

/// Checks that a local target, with every symbolic link resolved, lies under an allowed
/// directory and outside the stores. [`resolve`] compares names only, and a link under an
/// allowed directory can lead anywhere. The target need not exist: its nearest existing
/// parent is resolved. Other targets pass.
pub fn confine(
    target: &TargetUrl,
    allowed: &[String],
    forbidden: &[&str],
) -> Result<(), TargetError> {
    let Some(path) = target.local_path() else {
        return Ok(());
    };
    let real = real_path(&path).ok_or(TargetError::NotAllowed)?;
    let inside = |roots: Vec<PathBuf>| roots.iter().any(|root| real.starts_with(root));
    let permitted = inside(real_roots(allowed.iter().map(String::as_str)));
    if permitted && !inside(real_roots(forbidden.iter().copied())) {
        Ok(())
    } else {
        Err(TargetError::NotAllowed)
    }
}

/// The resolved directories of the local entries of a list.
fn real_roots<'entry>(entries: impl Iterator<Item = &'entry str>) -> Vec<PathBuf> {
    entries
        .filter_map(|entry| parse(entry).ok())
        .filter_map(|place| TargetUrl { place }.local_path())
        .filter_map(|path| real_path(&path))
        .collect()
}

/// The path with links resolved, though its last parts may not exist yet.
fn real_path(path: &std::path::Path) -> Option<PathBuf> {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            return Some(
                missing
                    .iter()
                    .rev()
                    .fold(real, |real, name| real.join(name)),
            );
        }
        missing.push(existing.file_name()?);
        existing = existing.parent()?;
    }
}

fn parse(text: &str) -> Result<Place, TargetError> {
    if text.starts_with('/') || text.chars().nth(1) == Some(':') {
        return local(text);
    }
    let (scheme, rest) = text.split_once("://").ok_or(TargetError::Malformed)?;
    match scheme {
        "s3" | "gs" | "gcs" => Err(TargetError::Unsupported),
        "file" if rest.starts_with('/') => local(rest),
        "blob" | "https" => azure(scheme, text, rest),
        _ => Err(TargetError::Malformed),
    }
}

fn local(text: &str) -> Result<Place, TargetError> {
    if text.contains(['?', '#']) {
        return Err(TargetError::Malformed);
    }
    let path = text.replace('\\', "/");
    let segments = checked_segments(path.trim_start_matches('/'))?;
    let rooted = path.starts_with('/') || is_drive(&segments[0]);
    if !rooted {
        return Err(TargetError::Malformed);
    }
    Ok(Place {
        kind: Kind::Local,
        account: String::new(),
        segments,
    })
}

fn azure(scheme: &str, text: &str, rest: &str) -> Result<Place, TargetError> {
    let url = url::Url::parse(text).map_err(|_| TargetError::Malformed)?;
    let bare = url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    let host = url.host_str().ok_or(TargetError::Malformed)?;
    let account = match scheme {
        "blob" => host,
        _ => host
            .strip_suffix(".blob.core.windows.net")
            .ok_or(TargetError::Unsupported)?,
    };
    let valid_account = (3..=24).contains(&account.len())
        && account
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let path = rest.split_once('/').map_or("", |(_, path)| path);
    let raw = path.split(['?', '#']).next().unwrap_or_default();
    if !bare || !valid_account || raw.contains('\\') {
        return Err(TargetError::Malformed);
    }
    Ok(Place {
        kind: Kind::Azure,
        account: account.to_string(),
        segments: checked_segments(raw)?,
    })
}

/// The decoded segments of a path. One trailing slash is allowed. An empty segment, a dot
/// segment and an empty path are not.
fn checked_segments(path: &str) -> Result<Vec<String>, TargetError> {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let segments = trimmed
        .split('/')
        .map(decode)
        .collect::<Result<Vec<_>, _>>()?;
    let bad = |segment: &String| {
        segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains(['/', '\\', '\0'])
    };
    if segments.iter().any(bad) {
        return Err(TargetError::Malformed);
    }
    Ok(segments)
}

/// A path segment with its `%XX` escapes decoded.
fn decode(segment: &str) -> Result<String, TargetError> {
    let mut bytes = Vec::with_capacity(segment.len());
    let mut rest = segment.bytes();
    while let Some(byte) = rest.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let pair: Vec<u8> = rest.by_ref().take(2).collect();
        let hex = std::str::from_utf8(&pair).map_err(|_| TargetError::Malformed)?;
        let value = u8::from_str_radix(hex, 16).map_err(|_| TargetError::Malformed)?;
        bytes.push(value);
    }
    String::from_utf8(bytes).map_err(|_| TargetError::Malformed)
}

/// A Windows drive such as `C:`.
fn is_drive(segment: &str) -> bool {
    segment.len() == 2 && segment.ends_with(':') && segment.as_bytes()[0].is_ascii_alphabetic()
}

#[cfg(test)]
mod tests;
