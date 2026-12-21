//! The lock probe against a store that refuses changes, and against stores that allow them.

use std::fmt;
use std::sync::Arc;

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};

use super::*;

/// What the fake store does with an overwrite.
#[derive(Clone, Copy, Debug)]
enum Overwrite {
    Refuse,
    Allow,
    /// Writes the object but reports a failure, as a broken store might.
    WriteAndFail,
}

/// An object store in memory that creates objects, and that refuses overwrites and deletes
/// as its settings say.
#[derive(Debug)]
struct Fake {
    inner: InMemory,
    overwrite: Overwrite,
    delete: bool,
}

impl Fake {
    fn store(overwrite: Overwrite, delete: bool) -> TrailStore {
        let inner = InMemory::new();
        TrailStore::new(Arc::new(Fake {
            inner,
            overwrite,
            delete,
        }))
    }
}

impl fmt::Display for Fake {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Fake")
    }
}

fn refused() -> object_store::Error {
    object_store::Error::Generic {
        store: "Fake",
        source: "the retention policy refuses the change".into(),
    }
}

#[async_trait::async_trait]
impl ObjectStore for Fake {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> Result<PutResult> {
        if matches!(options.mode, PutMode::Create) {
            return self.inner.put_opts(location, payload, options).await;
        }
        match self.overwrite {
            Overwrite::Refuse => Err(refused()),
            Overwrite::Allow => self.inner.put_opts(location, payload, options).await,
            Overwrite::WriteAndFail => {
                self.inner.put_opts(location, payload, options).await?;
                Err(refused())
            }
        }
    }

    async fn put_multipart_opts(
        &self,
        _: &Path,
        _: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        Err(refused())
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        if self.delete {
            return self.inner.delete_stream(locations);
        }
        stream::once(async { Err(refused()) }).boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> Result<()> {
        Err(refused())
    }
}

fn now() -> Timestamp {
    "2026-12-21T05:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn a_store_that_refuses_overwrite_and_delete_passes_and_keeps_the_probe() {
    let store = Fake::store(Overwrite::Refuse, false);

    let name = probe(&store, now()).await.unwrap();

    assert!(
        name.starts_with("lock-probe/20261221T050000.000000Z-"),
        "{name}"
    );
    let kept = store.read(&name).await.unwrap().unwrap();
    let expected = format!("push-audit lock probe {name}");
    assert_eq!(kept.as_ref(), expected.as_bytes());
    assert_eq!(store.list(PROBE_FOLDER).await.unwrap(), [name]);
}

#[tokio::test]
async fn a_store_that_allows_changes_is_refused() {
    let memory = TrailStore::new(Arc::new(InMemory::new()));
    let deletes = Fake::store(Overwrite::Refuse, true);
    let changed = Fake::store(Overwrite::WriteAndFail, false);
    let overwrites = Fake::store(Overwrite::Allow, false);

    let refused = [
        probe(&memory, now()).await.unwrap_err(),
        probe(&deletes, now()).await.unwrap_err(),
        probe(&changed, now()).await.unwrap_err(),
        probe(&overwrites, now()).await.unwrap_err(),
    ];

    assert!(matches!(refused[0], LockError::Unlocked("overwritten")));
    assert!(matches!(refused[1], LockError::Unlocked("deleted")));
    assert!(matches!(refused[2], LockError::Changed));
    assert!(matches!(refused[3], LockError::Unlocked("overwritten")));
    assert!(refused[1].to_string().contains("retention policy"));
}

#[tokio::test]
async fn a_store_of_local_files_is_refused_and_one_that_cannot_write_fails() {
    let directory = tempfile::tempdir().unwrap();
    let url = url::Url::from_directory_path(directory.path()).unwrap();
    let files = crate::sink::open(url.as_str()).await.unwrap();
    let broken = TrailStore::files(Arc::new(InMemory::new()), directory.path().join("gone"));

    let unlocked = probe(&files, now()).await.unwrap_err();
    let unwritable = probe(&broken, now()).await.unwrap_err();

    assert!(matches!(unlocked, LockError::Unlocked("overwritten")));
    assert!(matches!(unwritable, LockError::Write(_)));
}
