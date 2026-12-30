//! The object stores of the trail: the locked archive and the unlocked staging area.
//!
//! The archive is a container or bucket whose policy the operator locks. Only finalized daily
//! objects and manifests go there. Staging holds the parts of the open day and is deleted
//! after the day is finalized and verified. A store of local files syncs each object it
//! creates or deletes to disk before it reports success. A file can become visible before its
//! sync fails, so anything found in such a store is synced again before it is relied on.
//! An archive in a bucket that keeps versions reads each object by its only version
//! ([`bucket`]).

mod azure_container;
mod azure_hold;
mod azure_tier;
mod azure_xml;
pub mod bucket;
mod durable;
#[cfg(test)]
pub(crate) mod fake_bucket;
#[cfg(test)]
mod fake_upload;
mod keys;
mod object;
#[cfg(test)]
pub(crate) mod probe;
mod reading;
pub(crate) mod rest;
pub mod retention;
pub mod s3;
mod s3_bucket;
mod s3_signing;
mod s3_xml;
mod streamed;
mod usage;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::TryStreamExt;
use object_store::path::Path;
use object_store::{GetOptions, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload};

pub use azure_container::AzureContainer;
pub(crate) use azure_container::http_date;
pub use azure_hold::{HoldLog, LegalHold};
pub use azure_tier::{Availability, Rehydrate};
pub use bucket::VersionedBucket;
pub use durable::{Durability, Files};
pub use object::{open, open_archive};
pub use reading::ObjectRead;
pub use s3::S3Options;
pub use s3_bucket::S3Bucket;
pub use streamed::StreamedObject;

/// Why an object store refused or failed an operation.
#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    #[error("object {0} exists already")]
    Exists(String),
    #[error("the object store failed: {0}")]
    Store(#[from] object_store::Error),
    #[error("the object store cannot be opened: {0}")]
    Open(String),
    #[error("a local file cannot be synced to disk: {0}")]
    Sync(#[from] std::io::Error),
    #[error("object {0} has another version; it is not read")]
    Shadowed(String),
    #[error(
        "object {0} is hidden by a delete marker; it is not read. Do not let a lifecycle rule \
         expire current versions in the archive (docs/audit-trail.md#s3-lifecycle)"
    )]
    Hidden(String),
    #[error("the bucket refused a request: {0}")]
    Request(String),
    #[error(
        "object {name} is not locked for the retention: {reason}; the archive's default \
         lock may have changed (docs/audit-trail.md#the-storage-lock)"
    )]
    Unlocked { name: String, reason: String },
    #[error(
        "the archive refused to change the legal hold of object {name}: {answer}; \
         {right} (docs/audit-trail.md#legal-hold)"
    )]
    HoldRefused {
        name: String,
        /// The status and the provider's code.
        answer: String,
        right: &'static str,
    },
    #[error("object {0} was not read before its lock was checked")]
    Unpinned(String),
}

/// One object store, addressed by object names such as `manifests/0/2026-12-20.json`.
#[derive(Clone, Debug)]
pub struct TrailStore {
    objects: Arc<dyn ObjectStore>,
    /// What makes a change durable, for stores that need a step after the write.
    durability: Option<Arc<dyn Durability>>,
    /// The bucket's versions, for a store that reads each object by its only version.
    bucket: Option<Arc<dyn VersionedBucket>>,
    /// The days that each object must stay locked, checked when it is synced.
    lock_days: Option<i64>,
    /// The version of each object that this attempt wrote or read and has not checked yet. A
    /// sync checks the lock of exactly that version. Only an attempt ([`TrailStore::attempt`])
    /// pins versions, and its pins go with it, so a failed attempt leaves nothing behind.
    pinned: Option<Arc<Mutex<HashMap<String, String>>>>,
    /// What holds a version of an object, for a store that has legal holds: Azure only.
    holder: Option<Arc<dyn LegalHold>>,
    /// Every object written to the store is held at once, while a legal hold is on.
    hold_new: bool,
    /// Where the holds on new objects are written down.
    hold_log: Option<Arc<dyn HoldLog>>,
    /// What brings an archived version back, for a store that tiers its blobs: Azure only.
    rehydrator: Option<Arc<dyn Rehydrate>>,
}

impl TrailStore {
    pub fn new(objects: Arc<dyn ObjectStore>) -> TrailStore {
        TrailStore {
            objects,
            durability: None,
            bucket: None,
            lock_days: None,
            pinned: None,
            holder: None,
            hold_new: false,
            hold_log: None,
            rehydrator: None,
        }
    }

    /// The same store for one attempt to write or verify objects and check their lock, such
    /// as finalizing a day. It pins the version of each object it writes or reads, and its
    /// pins are dropped with it, whether the attempt succeeds or fails.
    pub fn attempt(&self) -> TrailStore {
        TrailStore {
            pinned: Some(Arc::default()),
            ..self.clone()
        }
    }

    /// The same store, which checks the lock of each object it syncs: its only version must
    /// be retained in compliance mode for `days` from its write time. Only a store that keeps
    /// versions checks it.
    pub fn requiring_lock(self, days: i64) -> TrailStore {
        TrailStore {
            lock_days: Some(days),
            ..self
        }
    }

    /// A store in a bucket that keeps versions. It reads each object by its only version and
    /// refuses an object with another version or a delete marker.
    pub fn versioned(
        objects: Arc<dyn ObjectStore>,
        bucket: Arc<dyn VersionedBucket>,
    ) -> TrailStore {
        TrailStore {
            bucket: Some(bucket),
            ..TrailStore::new(objects)
        }
    }

    /// The same store with the means to hold versions.
    pub fn with_holder(self, holder: Arc<dyn LegalHold>) -> TrailStore {
        TrailStore {
            holder: Some(holder),
            ..self
        }
    }

    /// The same store with the means to bring archived versions back.
    pub fn with_rehydrator(self, rehydrator: Arc<dyn Rehydrate>) -> TrailStore {
        TrailStore {
            rehydrator: Some(rehydrator),
            ..self
        }
    }

    /// The same store, which holds each object it writes from now on, if it can hold at all.
    pub fn holding_new(self) -> TrailStore {
        TrailStore {
            hold_new: self.holder.is_some(),
            ..self
        }
    }

    /// The same store, which writes down each hold that it sets on a new object.
    pub fn logging_holds(self, log: Arc<dyn HoldLog>) -> TrailStore {
        TrailStore {
            hold_log: Some(log),
            ..self
        }
    }

    /// The same store, which holds each object it writes when `on` and it can hold at all.
    pub fn holding(self, on: bool) -> TrailStore {
        match on {
            true => self.holding_new(),
            false => self,
        }
    }

    /// What holds versions of the store's objects, when it has legal holds.
    pub fn holder(&self) -> Option<&Arc<dyn LegalHold>> {
        self.holder.as_ref()
    }

    /// The bucket's versions, when the store keeps them.
    pub fn bucket(&self) -> Option<&Arc<dyn VersionedBucket>> {
        self.bucket.as_ref()
    }

    /// A store of the local files under `root`, synced to disk after each change.
    pub fn files(objects: Arc<dyn ObjectStore>, root: PathBuf) -> TrailStore {
        TrailStore::durable(objects, Arc::new(Files { root }))
    }

    /// A store whose changes `durability` makes durable after each write and delete.
    pub fn durable(objects: Arc<dyn ObjectStore>, durability: Arc<dyn Durability>) -> TrailStore {
        TrailStore {
            durability: Some(durability),
            ..TrailStore::new(objects)
        }
    }

    /// Writes a new object. An object of that name is never replaced.
    pub async fn create(&self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError> {
        self.create_version(name, bytes).await.map(|_| ())
    }

    /// Writes a new object and returns its version id, when the store keeps versions.
    pub(crate) async fn create_version(
        &self,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<Option<String>, SinkError> {
        let options = PutOptions::from(PutMode::Create);
        let written = self
            .objects
            .put_opts(&Path::from(name), PutPayload::from(bytes), options)
            .await;
        match written {
            Ok(result) => {
                self.settle(name, result.version.as_deref()).await?;
                Ok(result.version)
            }
            Err(object_store::Error::AlreadyExists { .. }) => Err(SinkError::Exists(name.into())),
            Err(error) => Err(error.into()),
        }
    }

    /// Makes an object that was just written durable, remembers its version for the lock check
    /// and holds it, while a legal hold is on.
    async fn settle(&self, name: &str, version: Option<&str>) -> Result<(), SinkError> {
        self.synced(name, true).await?;
        if let Some(version) = version {
            self.pin(name, version);
            self.hold(name, version).await?;
        }
        Ok(())
    }

    /// Holds a version that was just written, while a legal hold is on.
    async fn hold(&self, name: &str, version: &str) -> Result<(), SinkError> {
        let (Some(holder), true) = (&self.holder, self.hold_new) else {
            return Ok(());
        };
        holder.set_hold(name, version, true).await?;
        if let Some(log) = &self.hold_log {
            log.held(name, version).await;
        }
        Ok(())
    }

    /// The bytes of an object, or `None` when there is no such object. A store that keeps
    /// versions reads the object's only version.
    pub async fn read(&self, name: &str) -> Result<Option<Bytes>, SinkError> {
        let Some(bucket) = &self.bucket else {
            return self.read_at(name, GetOptions::default()).await;
        };
        let versions = bucket.versions(name).await?;
        let Some(version) = bucket::sole_version(&versions, name)? else {
            return Ok(None);
        };
        let read = self.read_version(name, &version).await?;
        if read.is_some() {
            self.pin(name, &version);
        }
        Ok(read)
    }

    /// Remembers `version` as the one of `name` that a sync must check, in a store that keeps
    /// versions.
    fn pin(&self, name: &str, version: &str) {
        if self.bucket.is_some() {
            self.with_pins(|pins| pins.insert(name.into(), version.into()));
        }
    }

    /// Runs `change` on the pins of an attempt. `None` for a store that is no attempt.
    fn with_pins<T>(&self, change: impl FnOnce(&mut HashMap<String, String>) -> T) -> Option<T> {
        let pinned = self.pinned.as_ref()?;
        let mut pins = pinned
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Some(change(&mut pins))
    }

    /// How many versions the store holds pinned, for checks that pins do not pile up.
    pub fn pins_held(&self) -> usize {
        self.with_pins(|pins| pins.len()).unwrap_or(0)
    }

    fn pinned_version(&self, name: &str) -> Result<String, SinkError> {
        let version = self.with_pins(|pins| pins.get(name).cloned()).flatten();
        version.ok_or_else(|| SinkError::Unpinned(name.into()))
    }

    /// The bytes of one version of an object, or `None` when there is no such version.
    pub(crate) async fn read_version(
        &self,
        name: &str,
        version: &str,
    ) -> Result<Option<Bytes>, SinkError> {
        let options = GetOptions {
            version: Some(version.into()),
            ..GetOptions::default()
        };
        self.read_at(name, options).await
    }

    async fn read_at(&self, name: &str, options: GetOptions) -> Result<Option<Bytes>, SinkError> {
        match self.objects.get_opts(&Path::from(name), options).await {
            Ok(found) => Ok(Some(found.bytes().await?)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The names of the objects under `prefix`, sorted. A store that keeps versions also
    /// lists the names that only a delete marker hides.
    pub async fn list(&self, prefix: &str) -> Result<Vec<String>, SinkError> {
        if let Some(bucket) = &self.bucket {
            let folder = format!("{}/", prefix.trim_end_matches('/'));
            return Ok(bucket::names(bucket.versions(&folder).await?));
        }
        let prefix = Path::from(prefix);
        let found: Vec<_> = self.objects.list(Some(&prefix)).try_collect().await?;
        let mut names: Vec<String> = found
            .into_iter()
            .map(|meta| meta.location.to_string())
            .collect();
        names.sort();
        Ok(names)
    }

    /// Deletes an object. Deleting an object that is gone already succeeds.
    pub async fn delete(&self, name: &str) -> Result<(), SinkError> {
        match self.objects.delete(&Path::from(name)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => self.synced(name, false).await,
            Err(error) => Err(error.into()),
        }
    }

    /// Makes an object that exists durable again, as a create does, and checks its lock when
    /// the store requires one. Call it before relying on an object that an earlier, possibly
    /// failed, run wrote.
    pub async fn sync(&self, name: &str) -> Result<(), SinkError> {
        self.synced(name, true).await?;
        let (Some(bucket), Some(days)) = (&self.bucket, self.lock_days) else {
            return Ok(());
        };
        let version = self.pinned_version(name)?;
        retention::check_locked(bucket.as_ref(), name, &version, days).await?;
        self.with_pins(|pins| pins.remove(name));
        Ok(())
    }

    async fn synced(&self, name: &str, created: bool) -> Result<(), SinkError> {
        let Some(durability) = self.durability.clone() else {
            return Ok(());
        };
        let name = name.to_string();
        let synced = tokio::task::spawn_blocking(move || durability.sync(&name, created)).await;
        Ok(synced.map_err(std::io::Error::other)??)
    }
}

#[cfg(test)]
mod tests {
    use object_store::memory::InMemory;

    use super::*;

    #[tokio::test]
    async fn an_object_is_written_once_and_listed_in_order() {
        let store = TrailStore::new(Arc::new(InMemory::new()));

        store.create("days/b", b"two".to_vec()).await.unwrap();
        store.create("days/a", b"one".to_vec()).await.unwrap();
        let again = store.create("days/a", b"other".to_vec()).await;

        assert!(matches!(again, Err(SinkError::Exists(name)) if name == "days/a"));
        assert_eq!(
            store.read("days/a").await.unwrap().unwrap().as_ref(),
            b"one"
        );
        assert_eq!(store.list("days").await.unwrap(), ["days/a", "days/b"]);
        assert!(store.list("other").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_missing_object_reads_as_none_and_deletes_quietly() {
        let store = TrailStore::new(Arc::new(InMemory::new()));
        store.create("staging/x", Vec::new()).await.unwrap();

        store.delete("staging/x").await.unwrap();
        store.delete("staging/x").await.unwrap();

        assert!(store.read("staging/x").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_versioned_store_reads_only_objects_with_one_version() {
        let (store, fake) = fake_bucket::FakeVersionedBucket::store(Default::default());
        store.create("days/a", b"one".to_vec()).await.unwrap();
        store.create("days/b", b"two".to_vec()).await.unwrap();
        store.create("days/c", b"three".to_vec()).await.unwrap();

        fake.replace("days/b", b"changed".to_vec()).await.unwrap();
        store.delete("days/c").await.unwrap();

        assert_eq!(
            store.read("days/a").await.unwrap().unwrap().as_ref(),
            b"one"
        );
        assert!(store.read("days/d").await.unwrap().is_none());
        let overwritten = store.read("days/b").await.unwrap_err();
        assert!(
            matches!(overwritten, SinkError::Shadowed(_)),
            "{overwritten}"
        );
        let deleted = store.read("days/c").await.unwrap_err();
        assert!(matches!(deleted, SinkError::Hidden(_)), "{deleted}");
        store.delete("days/e").await.unwrap();
        let expired = store.read("days/e").await.unwrap_err().to_string();
        assert!(expired.contains("lifecycle rule"), "{expired}");
        assert!(
            expired.contains("docs/audit-trail.md#s3-lifecycle"),
            "{expired}"
        );
        assert_eq!(
            store.list("days").await.unwrap(),
            ["days/a", "days/b", "days/c", "days/e"]
        );
        assert!(store.bucket().is_some());
        assert!(
            TrailStore::new(Arc::new(InMemory::new()))
                .bucket()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_versioned_store_checks_the_lock_of_what_it_syncs() {
        let (store, _) = fake_bucket::FakeVersionedBucket::store(fake_bucket::Settings {
            extend: fake_bucket::DeleteAnswer::Refuse,
            ..Default::default()
        });
        store.create("days/a", b"one".to_vec()).await.unwrap();

        store.sync("days/a").await.unwrap();
        let required = store.clone().requiring_lock(365).attempt();
        required.read("days/a").await.unwrap();
        required.sync("days/a").await.unwrap();
        let longer = store.requiring_lock(400).attempt();
        longer.read("days/a").await.unwrap();
        let refused = longer.sync("days/a").await.unwrap_err();

        assert!(matches!(refused, SinkError::Unlocked { .. }), "{refused}");
        let plain = TrailStore::new(Arc::new(InMemory::new())).requiring_lock(400);
        plain.create("days/a", Vec::new()).await.unwrap();
        plain.sync("days/a").await.unwrap();
    }

    #[tokio::test]
    async fn the_lock_is_checked_on_the_version_that_was_read() {
        let (store, fake) = fake_bucket::FakeVersionedBucket::store(Default::default());
        let store = store.requiring_lock(365).attempt();
        store.create("days/a", b"one".to_vec()).await.unwrap();
        store.read("days/a").await.unwrap();

        fake.replace("days/a", b"two".to_vec()).await.unwrap();
        let replaced = store.sync("days/a").await.unwrap_err();

        assert!(matches!(replaced, SinkError::Shadowed(_)), "{replaced}");
        let unread = TrailStore::versioned(fake.clone(), fake).requiring_lock(365);
        let unread = unread.attempt();
        let refused = unread.sync("days/a").await.unwrap_err();
        assert!(matches!(refused, SinkError::Unpinned(_)), "{refused}");
    }

    #[tokio::test]
    async fn only_an_attempt_pins_versions_and_its_pins_go_with_it() {
        let (store, _) = fake_bucket::FakeVersionedBucket::store(Default::default());
        let store = store.requiring_lock(365);
        store.create("days/a", b"one".to_vec()).await.unwrap();
        store.read("days/a").await.unwrap();
        assert_eq!(store.pins_held(), 0);

        let attempt = store.attempt();
        attempt.read("days/a").await.unwrap();
        attempt.create("days/b", b"two".to_vec()).await.unwrap();

        assert_eq!(attempt.pins_held(), 2);
        assert_eq!(store.attempt().pins_held(), 0);
        attempt.sync("days/a").await.unwrap();
        assert_eq!(attempt.pins_held(), 1);
        let unread = store.sync("days/a").await.unwrap_err();
        assert!(matches!(unread, SinkError::Unpinned(_)), "{unread}");
    }

    #[tokio::test]
    async fn a_store_of_files_syncs_what_it_creates_and_deletes() {
        let directory = tempfile::tempdir().unwrap();
        let objects = object_store::local::LocalFileSystem::new_with_prefix(directory.path());
        let store = TrailStore::files(Arc::new(objects.unwrap()), directory.path().into());

        store.create("days/0/a", b"kept".to_vec()).await.unwrap();
        assert_eq!(
            std::fs::read(directory.path().join("days/0/a")).unwrap(),
            b"kept"
        );
        store.delete("days/0/a").await.unwrap();

        assert!(!directory.path().join("days/0/a").exists());
        let gone = TrailStore::files(Arc::new(InMemory::new()), directory.path().join("gone"));
        assert!(matches!(
            gone.create("y", Vec::new()).await,
            Err(SinkError::Sync(_))
        ));
    }
}
