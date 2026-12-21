//! The object stores of the trail: the locked archive and the unlocked staging area.
//!
//! The archive is a container or bucket whose policy the operator locks. Only finalized daily
//! objects and manifests go there. Staging holds the parts of the open day and is deleted
//! after the day is finalized and verified. A store of local files syncs each object it
//! creates or deletes to disk before it reports success. A file can become visible before its
//! sync fails, so anything found in such a store is synced again before it is relied on.

mod durable;
mod object;
pub mod s3;

use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::TryStreamExt;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload};

pub use durable::{Durability, Files};
pub use object::open;
pub use s3::S3Options;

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
}

/// One object store, addressed by object names such as `manifests/0/2026-12-20.json`.
#[derive(Clone, Debug)]
pub struct TrailStore {
    objects: Arc<dyn ObjectStore>,
    /// What makes a change durable, for stores that need a step after the write.
    durability: Option<Arc<dyn Durability>>,
}

impl TrailStore {
    pub fn new(objects: Arc<dyn ObjectStore>) -> TrailStore {
        TrailStore {
            objects,
            durability: None,
        }
    }

    /// A store of the local files under `root`, synced to disk after each change.
    pub fn files(objects: Arc<dyn ObjectStore>, root: PathBuf) -> TrailStore {
        TrailStore::durable(objects, Arc::new(Files { root }))
    }

    /// A store whose changes `durability` makes durable after each write and delete.
    pub fn durable(objects: Arc<dyn ObjectStore>, durability: Arc<dyn Durability>) -> TrailStore {
        TrailStore {
            objects,
            durability: Some(durability),
        }
    }

    /// Writes a new object. An object of that name is never replaced.
    pub async fn create(&self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError> {
        let options = PutOptions::from(PutMode::Create);
        let written = self
            .objects
            .put_opts(&Path::from(name), PutPayload::from(bytes), options)
            .await;
        match written {
            Ok(_) => self.synced(name, true).await,
            Err(object_store::Error::AlreadyExists { .. }) => Err(SinkError::Exists(name.into())),
            Err(error) => Err(error.into()),
        }
    }

    /// Replaces an object. Only the lock probe calls it, and a locked archive must refuse it.
    pub(crate) async fn overwrite(&self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError> {
        let options = PutOptions::from(PutMode::Overwrite);
        self.objects
            .put_opts(&Path::from(name), PutPayload::from(bytes), options)
            .await?;
        self.synced(name, true).await
    }

    /// The bytes of an object, or `None` when there is no such object.
    pub async fn read(&self, name: &str) -> Result<Option<Bytes>, SinkError> {
        match self.objects.get(&Path::from(name)).await {
            Ok(found) => Ok(Some(found.bytes().await?)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The names of the objects under `prefix`, sorted.
    pub async fn list(&self, prefix: &str) -> Result<Vec<String>, SinkError> {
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

    /// Makes an object that exists durable again, as a create does. Call it before relying on
    /// an object that an earlier, possibly failed, run wrote.
    pub async fn sync(&self, name: &str) -> Result<(), SinkError> {
        self.synced(name, true).await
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
