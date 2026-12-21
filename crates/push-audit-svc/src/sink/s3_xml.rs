//! The XML answers of S3 that push-audit reads: Object Lock settings, the retention of an
//! object version, the list of versions and the code of an error.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::SinkError;
use super::bucket::{LockConfiguration, ObjectVersion, Retention};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ObjectLockConfiguration {
    object_lock_enabled: Option<String>,
    rule: Option<Rule>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Rule {
    default_retention: Option<DefaultRetention>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DefaultRetention {
    mode: Option<String>,
    days: Option<i64>,
    years: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RetentionAnswer {
    mode: String,
    retain_until_date: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListVersionsResult {
    #[serde(default)]
    is_truncated: bool,
    next_key_marker: Option<String>,
    next_version_id_marker: Option<String>,
    #[serde(default)]
    version: Vec<Entry>,
    #[serde(default)]
    delete_marker: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Entry {
    key: String,
    version_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ErrorAnswer {
    code: String,
    #[serde(default)]
    message: String,
}

/// One page of a list of versions: the full keys, and where the next page starts.
#[derive(Debug, PartialEq, Eq)]
pub struct VersionsPage {
    pub versions: Vec<ObjectVersion>,
    /// The key marker and version id marker of the next page, when there is one.
    pub next: Option<(String, String)>,
}

/// The Object Lock settings of a bucket.
pub fn lock_configuration(xml: &str) -> Result<LockConfiguration, SinkError> {
    let answer: ObjectLockConfiguration = parse(xml)?;
    let retention = answer.rule.and_then(|rule| rule.default_retention);
    Ok(LockConfiguration {
        enabled: answer.object_lock_enabled.as_deref() == Some("Enabled"),
        mode: retention
            .as_ref()
            .and_then(|retention| retention.mode.clone()),
        days: retention.as_ref().and_then(|retention| retention.days),
        years: retention.and_then(|retention| retention.years),
    })
}

/// The retention of an object version.
pub fn retention(xml: &str) -> Result<Retention, SinkError> {
    let answer: RetentionAnswer = parse(xml)?;
    Ok(Retention {
        mode: answer.mode,
        retain_until: answer.retain_until_date,
    })
}

/// One page of a list of versions, with full keys.
pub fn versions_page(xml: &str) -> Result<VersionsPage, SinkError> {
    let answer: ListVersionsResult = parse(xml)?;
    let entries = |entries: Vec<Entry>, delete_marker: bool| {
        entries.into_iter().map(move |entry| ObjectVersion {
            name: entry.key,
            version: entry.version_id,
            delete_marker,
        })
    };
    let mut versions: Vec<ObjectVersion> = entries(answer.version, false).collect();
    versions.extend(entries(answer.delete_marker, true));
    let next = match (answer.next_key_marker, answer.next_version_id_marker) {
        (Some(key), Some(version)) if answer.is_truncated => Some((key, version)),
        (Some(key), None) if answer.is_truncated => Some((key, String::new())),
        _ if answer.is_truncated => return Err(unreadable()),
        _ => None,
    };
    Ok(VersionsPage { versions, next })
}

/// The code of an S3 error answer, such as `AccessDenied`. `None` when it has none.
pub fn error_code(xml: &str) -> Option<String> {
    parse::<ErrorAnswer>(xml).ok().map(|answer| answer.code)
}

/// Whether an error answer says that the object is locked. MinIO answers a locked version
/// with `InvalidRequest` and a message about WORM protection.
pub fn says_locked(xml: &str) -> bool {
    parse::<ErrorAnswer>(xml)
        .is_ok_and(|answer| answer.code == "InvalidRequest" && answer.message.contains("WORM"))
}

fn parse<T: for<'de> Deserialize<'de>>(xml: &str) -> Result<T, SinkError> {
    quick_xml::de::from_str(xml).map_err(|_| unreadable())
}

fn unreadable() -> SinkError {
    SinkError::Request("the bucket's answer cannot be read".into())
}

#[cfg(test)]
mod tests;
