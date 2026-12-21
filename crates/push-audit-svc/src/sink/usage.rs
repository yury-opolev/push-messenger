//! The size of what a store holds under a prefix, for the status.

use futures_util::TryStreamExt;
use object_store::ObjectStore;
use object_store::path::Path;

use super::{SinkError, TrailStore};

impl TrailStore {
    /// The total size in bytes of the objects under `prefix`. A store that keeps versions
    /// counts only the current version of each object.
    pub async fn total_size(&self, prefix: &str) -> Result<u64, SinkError> {
        let prefix = Path::from(prefix);
        let sizes: Vec<u64> = self
            .objects
            .list(Some(&prefix))
            .map_ok(|meta| meta.size)
            .try_collect()
            .await?;
        Ok(sizes.iter().sum())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use object_store::memory::InMemory;

    use super::*;

    #[tokio::test]
    async fn the_size_counts_only_objects_under_the_prefix() {
        let store = TrailStore::new(Arc::new(InMemory::new()));
        store.create("days/a", vec![0; 10]).await.unwrap();
        store.create("days/b/c", vec![0; 5]).await.unwrap();
        store.create("manifests/x", vec![0; 100]).await.unwrap();

        assert_eq!(store.total_size("days").await.unwrap(), 15);
        assert_eq!(store.total_size("none").await.unwrap(), 0);
    }
}
