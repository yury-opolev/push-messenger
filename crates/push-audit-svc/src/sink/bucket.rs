//! A bucket that keeps object versions, as S3 Object Lock does.
//!
//! Such a bucket accepts a new version of a locked object, and a delete only adds a delete
//! marker. Either hides the locked version from a plain read. So an archive in such a bucket
//! reads each object by its version id, and only when the object has exactly one version.
//! An object with a newer version or a delete marker is refused. Listing the archive lists
//! every name that has a version or a delete marker, so a deleted object is never skipped.

use chrono::{DateTime, Utc};

use super::SinkError;

/// One version or delete marker of an object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectVersion {
    /// The object's name in the store, without the store's prefix.
    pub name: String,
    pub version: String,
    pub delete_marker: bool,
    /// When the version was written, by the bucket's clock.
    pub written: Option<DateTime<Utc>>,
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
    /// Every version and delete marker of the objects whose names start with `prefix`.
    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError>;

    /// The bucket's Object Lock settings. `None` when the bucket has none.
    async fn lock_configuration(&self) -> Result<Option<LockConfiguration>, SinkError>;

    /// The retention of one version. `None` when it has none.
    async fn retention(&self, name: &str, version: &str) -> Result<Option<Retention>, SinkError>;

    /// Tries to keep one version in compliance mode until `until`. A retention in compliance
    /// mode can be extended, never shortened.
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
}
