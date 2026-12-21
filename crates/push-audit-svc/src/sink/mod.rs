//! The object stores of the trail: the locked archive and the unlocked staging area.
//!
//! The archive is a container or bucket whose policy the operator locks. Only finalized daily
//! objects and manifests go there. Staging holds the parts of the open day and is deleted
//! after the day is finalized and verified.

mod object;

use std::sync::Arc;

use bytes::Bytes;
use futures_util::TryStreamExt;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload};

pub use object::open;

/// Why an object store refused or failed an operation.
#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    #[error("object {0} exists already")]
    Exists(String),
    #[error("the object store failed: {0}")]
    Store(#[from] object_store::Error),
    #[error("the object store cannot be opened: {0}")]
    Open(String),
}

/// One object store, addressed by object names such as `manifests/0/2026-12-20.json`.
#[derive(Clone, Debug)]
pub struct TrailStore {
    objects: Arc<dyn ObjectStore>,
}

impl TrailStore {
    pub fn new(objects: Arc<dyn ObjectStore>) -> TrailStore {
        TrailStore { objects }
    }

    /// Writes a new object. An object of that name is never replaced.
    pub async fn create(&self, name: &str, bytes: Vec<u8>) -> Result<(), SinkError> {
        let options = PutOptions::from(PutMode::Create);
        let written = self
            .objects
            .put_opts(&Path::from(name), PutPayload::from(bytes), options)
            .await;
        match written {
            Ok(_) => Ok(()),
            Err(object_store::Error::AlreadyExists { .. }) => Err(SinkError::Exists(name.into())),
            Err(error) => Err(error.into()),
        }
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
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(error.into()),
        }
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
}
