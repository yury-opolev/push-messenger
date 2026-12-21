//! An object store in memory that can refuse deletes and hold uploads, for the failures that
//! a real store has.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};
use tokio::sync::{Notify, Semaphore};

#[derive(Debug)]
pub struct Faulty {
    inner: Arc<InMemory>,
    deletes_left: AtomicI64,
    /// While set, each upload under the prefix waits for a permit.
    held: std::sync::Mutex<Option<(String, Arc<Semaphore>)>>,
    /// Told when an upload starts to wait.
    pub waiting: Notify,
}

impl Faulty {
    pub fn over(inner: Arc<InMemory>) -> Faulty {
        Faulty {
            inner,
            deletes_left: AtomicI64::new(i64::MAX),
            held: std::sync::Mutex::new(None),
            waiting: Notify::new(),
        }
    }

    /// Lets `count` more deletes succeed, then refuses every other.
    pub fn refuse_deletes_after(&self, count: i64) {
        self.deletes_left.store(count, Ordering::SeqCst);
    }

    /// Holds every upload from now on, until the returned gate has permits.
    pub fn hold_uploads(&self) -> Arc<Semaphore> {
        self.hold_uploads_under("")
    }

    /// Holds every upload under `prefix` from now on, until the returned gate has permits.
    pub fn hold_uploads_under(&self, prefix: &str) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *self.held.lock().unwrap() = Some((prefix.to_string(), gate.clone()));
        gate
    }

    fn gate(&self, location: &Path) -> Option<Arc<Semaphore>> {
        let held = self.held.lock().unwrap();
        let (prefix, gate) = held.as_ref()?;
        location
            .as_ref()
            .starts_with(prefix.as_str())
            .then(|| gate.clone())
    }
}

impl fmt::Display for Faulty {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Faulty")
    }
}

fn refused() -> object_store::Error {
    object_store::Error::Generic {
        store: "Faulty",
        source: "the store refused".into(),
    }
}

#[async_trait::async_trait]
impl ObjectStore for Faulty {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> Result<PutResult> {
        if let Some(gate) = self.gate(location) {
            self.waiting.notify_one();
            gate.acquire().await.map_err(|_| refused())?.forget();
        }
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        if self.deletes_left.fetch_sub(1, Ordering::SeqCst) <= 0 {
            return stream::once(async { Err(refused()) }).boxed();
        }
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}
