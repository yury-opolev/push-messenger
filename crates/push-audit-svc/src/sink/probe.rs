//! Instruments for the tests of streaming. A [`Gauge`] counts the bytes that a reader has handed
//! out and the bytes that a writer has taken, and keeps the most that were in between: the bytes
//! in flight. [`ProbedStore`] counts what its object store reads and uploads, and
//! [`ProbedBlobs`] counts what a whole-object read of an attachment store hands out.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, GetResultPayload, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use push_domain::{AttachmentId, BlobPage, BlobRead, BlobStore, ByteStream, DomainResult};

#[derive(Debug, Default)]
pub(crate) struct Gauge {
    handed_out: AtomicU64,
    taken: AtomicU64,
    peak: AtomicU64,
}

impl Gauge {
    pub(crate) fn new() -> Arc<Gauge> {
        Arc::new(Gauge::default())
    }

    fn hand_out(&self, bytes: usize) {
        let total = self.handed_out.fetch_add(bytes as u64, Ordering::SeqCst) + bytes as u64;
        let in_flight = total.saturating_sub(self.taken.load(Ordering::SeqCst));
        self.peak.fetch_max(in_flight, Ordering::SeqCst);
    }

    fn take(&self, bytes: u64) {
        self.taken.fetch_add(bytes, Ordering::SeqCst);
    }

    /// The most bytes that were in flight at once.
    pub(crate) fn peak(&self) -> u64 {
        self.peak.load(Ordering::SeqCst)
    }

    /// The bytes that readers handed out in all.
    pub(crate) fn total(&self) -> u64 {
        self.handed_out.load(Ordering::SeqCst)
    }
}

/// An object store that reports its reads and uploads to a gauge.
#[derive(Debug)]
pub(crate) struct ProbedStore {
    inner: Arc<dyn ObjectStore>,
    gauge: Arc<Gauge>,
}

impl ProbedStore {
    pub(crate) fn new(inner: Arc<dyn ObjectStore>, gauge: Arc<Gauge>) -> ProbedStore {
        ProbedStore { inner, gauge }
    }
}

impl fmt::Display for ProbedStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ProbedStore")
    }
}

#[derive(Debug)]
struct ProbedUpload {
    inner: Box<dyn MultipartUpload>,
    gauge: Arc<Gauge>,
}

#[async_trait]
impl MultipartUpload for ProbedUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        let bytes = data.content_length() as u64;
        let part = self.inner.put_part(data);
        let gauge = self.gauge.clone();
        Box::pin(async move {
            part.await?;
            gauge.take(bytes);
            Ok(())
        })
    }

    async fn complete(&mut self) -> Result<PutResult> {
        self.inner.complete().await
    }

    async fn abort(&mut self) -> Result<()> {
        self.inner.abort().await
    }
}

#[async_trait]
impl ObjectStore for ProbedStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> Result<PutResult> {
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        let inner = self.inner.put_multipart_opts(location, options).await?;
        let gauge = self.gauge.clone();
        Ok(Box::new(ProbedUpload { inner, gauge }))
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        let found = self.inner.get_opts(location, options).await?;
        let GetResult {
            payload,
            meta,
            range,
            attributes,
            extensions,
        } = found;
        let bare = GetResult {
            payload,
            meta: meta.clone(),
            range: range.clone(),
            attributes: Default::default(),
            extensions: Default::default(),
        };
        let gauge = self.gauge.clone();
        let counted = bare
            .into_stream()
            .inspect(move |part| {
                if let Ok(part) = part {
                    gauge.hand_out(part.len());
                }
            })
            .boxed();
        Ok(GetResult {
            payload: GetResultPayload::Stream(counted),
            meta,
            range,
            attributes,
            extensions,
        })
    }
    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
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

/// An attachment store whose whole-object reads report to a gauge. A read of a range is not
/// counted.
pub(crate) struct ProbedBlobs {
    inner: Arc<dyn BlobStore>,
    gauge: Arc<Gauge>,
}

impl ProbedBlobs {
    pub(crate) fn new(inner: Arc<dyn BlobStore>, gauge: Arc<Gauge>) -> ProbedBlobs {
        ProbedBlobs { inner, gauge }
    }
}

#[async_trait]
impl BlobStore for ProbedBlobs {
    async fn put(&self, id: AttachmentId, body: ByteStream, max: u64) -> DomainResult<u64> {
        self.inner.put(id, body, max).await
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        let whole = range.is_none();
        let Some(read) = self.inner.get(id, range).await? else {
            return Ok(None);
        };
        let gauge = self.gauge.clone();
        let BlobRead {
            body,
            size,
            total_size,
        } = read;
        let body = body.inspect(move |part| {
            if let (true, Ok(part)) = (whole, part) {
                gauge.hand_out(part.len());
            }
        });
        Ok(Some(BlobRead {
            body: Box::pin(body),
            size,
            total_size,
        }))
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        self.inner.delete(id).await
    }

    async fn list(&self, before: DateTime<Utc>, page: Option<String>) -> DomainResult<BlobPage> {
        self.inner.list(before, page).await
    }
}

#[cfg(test)]
mod tests;
