//! A bucket that keeps object versions: S3 with Object Lock, or an Azure container with
//! version-level immutability.
//!
//! Such a bucket may accept a new version of a locked object, and a delete may only add a
//! delete marker or keep the version as a previous one. Either hides the locked version from
//! a plain read. So an archive in such a bucket reads each object by its version id, and only
//! when the object has exactly one version. An object with a newer version or a delete marker
//! is refused. On Azure, a name whose versions are all previous ones counts as hidden by a
//! delete marker. Listing the archive lists every name that has a version or a delete marker, so a
//! deleted object is never skipped.

use std::future::Future;

use chrono::{DateTime, Utc};

use super::SinkError;
use super::keys::Prefix;

/// The access tier of a blob version. Only Azure tiers its blobs here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Hot,
    Cool,
    Cold,
    /// Offline: the bytes cannot be read until the blob is rehydrated.
    Archive,
    /// An archived blob that was asked back and is still being copied to an online tier.
    Rehydrating,
}

impl Tier {
    /// The tier from the properties of a listed blob: its `AccessTier` and, for an archived
    /// blob that is coming back, its `ArchiveStatus`. `None` for a tier that is not known.
    pub fn from_properties(tier: Option<&str>, archive_status: Option<&str>) -> Option<Tier> {
        if archive_status.is_some_and(|status| status.starts_with("rehydrate-pending")) {
            return Some(Tier::Rehydrating);
        }
        match tier? {
            "Hot" => Some(Tier::Hot),
            "Cool" => Some(Tier::Cool),
            "Cold" => Some(Tier::Cold),
            "Archive" => Some(Tier::Archive),
            _ => None,
        }
    }

    /// The word for the tier in the status and the metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Hot => "hot",
            Tier::Cool => "cool",
            Tier::Cold => "cold",
            Tier::Archive => "archive",
            Tier::Rehydrating => "rehydrating",
        }
    }
}

/// One version or delete marker of an object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectVersion {
    /// The object's name in the store, without the store's prefix.
    pub name: String,
    pub version: String,
    pub delete_marker: bool,
    /// When the version was written, by the bucket's clock.
    pub written: Option<DateTime<Utc>>,
    /// The access tier, for a store that tiers its blobs. S3 leaves it `None`.
    pub tier: Option<Tier>,
    /// The size in bytes, when the list says it.
    pub size: Option<u64>,
}

/// The provider of a bucket: what its lock is called and how an operator repairs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    S3,
    Azure,
}

impl Provider {
    /// The mode of a retention that nobody can shorten or remove.
    pub fn locked_mode(self) -> &'static str {
        match self {
            Provider::S3 => "COMPLIANCE",
            Provider::Azure => "Locked",
        }
    }

    /// What lets push-audit extend a short retention.
    pub fn extension_right(self) -> &'static str {
        match self {
            Provider::S3 => "grant push-audit s3:PutObjectRetention on the archive",
            Provider::Azure => {
                "grant push-audit Microsoft.Storage/storageAccounts/blobServices/containers/\
                 blobs/immutableStorage/runAsSuperUser/action on the archive container"
            }
        }
    }

    /// What lets push-audit set or clear a legal hold on a version.
    pub fn hold_right(self) -> &'static str {
        match self {
            Provider::S3 => "an S3 archive has no legal hold",
            Provider::Azure => {
                "grant push-audit Microsoft.Storage/storageAccounts/blobServices/containers/\
                 blobs/immutableStorage/runAsSuperUser/action on the archive container"
            }
        }
    }

    /// What gives each object of the archive a version id.
    pub fn versioning(self) -> &'static str {
        match self {
            Provider::S3 => "enable S3 Object Lock on the bucket",
            Provider::Azure => {
                "enable blob versioning on the account and version-level immutability on the \
                 container"
            }
        }
    }

    /// The setting that locks the archive for the retention.
    pub fn lock_setting(self) -> &'static str {
        match self {
            Provider::S3 => {
                "set a default retention in COMPLIANCE mode of at least the retention on the \
                 bucket"
            }
            Provider::Azure => {
                "enable version-level immutability on the container and lock its default \
                 time-based retention policy of at least the retention"
            }
        }
    }
}

/// The settings of a bucket that lock every new object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockSettings {
    /// S3 Object Lock. `None` when the bucket has none.
    ObjectLock(Option<LockConfiguration>),
    /// Whether an Azure container supports version-level immutability. `None` when the
    /// container does not say. Its default policy is proven by the probe's own policy, because
    /// only the management API shows it.
    VersionLevel(Option<bool>),
}

/// The Object Lock settings of a bucket.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockConfiguration {
    pub enabled: bool,
    /// The mode of the default retention, such as `COMPLIANCE`.
    pub mode: Option<String>,
    pub days: Option<i64>,
    pub years: Option<i64>,
}

/// The retention of one object version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retention {
    pub mode: String,
    pub retain_until: DateTime<Utc>,
}

/// The answer to deleting one object version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionDelete {
    Deleted,
    /// The bucket refused it: access denied.
    Refused,
}

/// The answer to a change of an object's current version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The bucket made the change. A new version names its id.
    Done(Option<String>),
    /// The bucket refused it with its own lock refusal.
    Refused,
}

/// The answer to extending the retention of one version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extension {
    Extended,
    /// The bucket refused it, such as for a missing `s3:PutObjectRetention` right.
    Refused,
}

/// The requests on a versioned bucket that `object_store` cannot send. Names are relative to
/// the store's prefix.
#[async_trait::async_trait]
pub trait VersionedBucket: std::fmt::Debug + Send + Sync {
    fn provider(&self) -> Provider;

    /// Every version and delete marker of the objects whose names start with `prefix`.
    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError>;

    /// The bucket's settings that lock every new object.
    async fn lock_settings(&self) -> Result<LockSettings, SinkError>;

    /// The retention of one version. `None` when it has none.
    async fn retention(&self, name: &str, version: &str) -> Result<Option<Retention>, SinkError>;

    /// Tries to delete the object's current version, as a plain delete does.
    async fn delete_current(&self, name: &str) -> Result<Change, SinkError>;

    /// Tries to replace the object with `bytes`, as a plain write does.
    async fn replace(&self, name: &str, bytes: Vec<u8>) -> Result<Change, SinkError>;

    /// Tries to keep one version in the provider's locked mode until `until`. A locked
    /// retention can be extended, never shortened.
    async fn extend_retention(
        &self,
        name: &str,
        version: &str,
        until: DateTime<Utc>,
    ) -> Result<Extension, SinkError>;

    /// Tries to delete one version for good.
    async fn delete_version(&self, name: &str, version: &str) -> Result<VersionDelete, SinkError>;
}

/// The version to read of the object `name`: `None` when it has no version at all. An object
/// with a delete marker is refused as hidden, and one with more than one version as shadowed.
/// A lifecycle rule that expires current versions leaves only a delete marker, or one with
/// the old version, so it is refused too.
pub fn sole_version(versions: &[ObjectVersion], name: &str) -> Result<Option<String>, SinkError> {
    Ok(sole(versions, name)?.map(|only| only.version.clone()))
}

/// The only version of the object `name`, as [`sole_version`] finds it.
pub fn sole<'versions>(
    versions: &'versions [ObjectVersion],
    name: &str,
) -> Result<Option<&'versions ObjectVersion>, SinkError> {
    let own: Vec<&ObjectVersion> = versions
        .iter()
        .filter(|version| version.name == name)
        .collect();
    if own.iter().any(|version| version.delete_marker) {
        return Err(SinkError::Hidden(name.into()));
    }
    match own.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(*only)),
        _ => Err(SinkError::Shadowed(name.into())),
    }
}

/// One page of a list of versions that keeps a deleted object as a previous version: each
/// version with its full key and whether it is current, and the marker of the next page.
#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub versions: Vec<(ObjectVersion, bool)>,
    pub next: Option<String>,
}

/// Every version that `fetch` lists page by page, named relative to `prefix`, with a delete
/// marker for each name without a current version. `fetch` gets the marker of the page.
pub async fn listed<F, Fetched>(
    prefix: &Prefix,
    mut fetch: F,
) -> Result<Vec<ObjectVersion>, SinkError>
where
    F: FnMut(Option<String>) -> Fetched,
    Fetched: Future<Output = Result<Page, SinkError>>,
{
    let mut found = Vec::new();
    let mut marker: Option<String> = None;
    loop {
        let page = fetch(marker.clone()).await?;
        found.extend(page.versions.into_iter().filter_map(|(version, current)| {
            let name = prefix.name_of(&version.name)?;
            Some((ObjectVersion { name, ..version }, current))
        }));
        match page.next {
            Some(next) if marker.as_ref() == Some(&next) => {
                return Err(SinkError::Request(
                    "the list of versions repeats a page".into(),
                ));
            }
            Some(next) => marker = Some(next),
            None => return Ok(marking_previous(found)),
        }
    }
}

/// `versions` with a delete marker added for each name that has no current version. Azure
/// keeps a deleted object as a previous version instead of adding a marker. Each
/// version comes with whether it is current.
pub fn marking_previous(versions: Vec<(ObjectVersion, bool)>) -> Vec<ObjectVersion> {
    let mut current: Vec<&str> = versions
        .iter()
        .filter(|(_, current)| *current)
        .map(|(version, _)| version.name.as_str())
        .collect();
    current.sort_unstable();
    let mut markers: Vec<ObjectVersion> = versions
        .iter()
        .filter(|(version, _)| current.binary_search(&version.name.as_str()).is_err())
        .map(|(version, _)| ObjectVersion {
            name: version.name.clone(),
            version: String::new(),
            delete_marker: true,
            written: None,
            tier: None,
            size: None,
        })
        .collect();
    markers.sort_by(|one, other| one.name.cmp(&other.name));
    markers.dedup_by(|one, other| one.name == other.name);
    let mut all: Vec<ObjectVersion> = versions.into_iter().map(|(version, _)| version).collect();
    all.extend(markers);
    all
}

/// The distinct names of `versions`, sorted, delete markers included.
pub fn names(versions: Vec<ObjectVersion>) -> Vec<String> {
    let mut names: Vec<String> = versions.into_iter().map(|version| version.name).collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(name: &str, id: &str, delete_marker: bool) -> ObjectVersion {
        ObjectVersion {
            name: name.into(),
            version: id.into(),
            delete_marker,
            written: None,
            tier: None,
            size: None,
        }
    }

    #[test]
    fn only_an_object_with_one_version_is_read_by_that_version() {
        let versions = [
            version("days/a", "1", false),
            version("days/ab", "2", false),
            version("days/ab", "3", false),
            version("days/c", "4", false),
            version("days/c", "5", true),
            version("days/d", "6", true),
        ];

        assert_eq!(sole_version(&versions, "days/a").unwrap().unwrap(), "1");
        assert_eq!(sole_version(&versions, "days/b").unwrap(), None);
        let shadowed = sole_version(&versions, "days/ab").unwrap_err();
        assert!(matches!(&shadowed, SinkError::Shadowed(name) if name == "days/ab"));
        for hidden in ["days/c", "days/d"] {
            let refused = sole_version(&versions, hidden).unwrap_err();
            assert!(
                matches!(&refused, SinkError::Hidden(name) if name == hidden),
                "{refused}"
            );
        }
        let message = sole_version(&versions, "days/d").unwrap_err().to_string();
        assert!(
            message.contains("docs/audit-trail.md#s3-lifecycle"),
            "{message}"
        );
        assert_eq!(
            names(versions.to_vec()),
            ["days/a", "days/ab", "days/c", "days/d"]
        );
    }

    #[test]
    fn a_name_without_a_current_version_is_hidden_by_a_marker() {
        let versions = vec![
            (version("days/a", "1", false), true),
            (version("days/b", "2", false), false),
            (version("days/b", "3", false), false),
            (version("days/c", "4", false), false),
            (version("days/c", "5", false), true),
        ];

        let marked = marking_previous(versions);

        assert_eq!(sole_version(&marked, "days/a").unwrap().unwrap(), "1");
        let hidden = sole_version(&marked, "days/b").unwrap_err();
        assert!(matches!(hidden, SinkError::Hidden(_)), "{hidden}");
        let shadowed = sole_version(&marked, "days/c").unwrap_err();
        assert!(matches!(shadowed, SinkError::Shadowed(_)), "{shadowed}");
        assert_eq!(marked.iter().filter(|one| one.delete_marker).count(), 1);
    }
}
