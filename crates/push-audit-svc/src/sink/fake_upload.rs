//! A multipart upload into `FakeVersionedBucket`: the parts are kept until the upload completes,
//! and then they become one new version, as in a bucket that keeps versions. An aborted upload
//! leaves nothing behind.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use object_store::memory::InMemory;
use object_store::{MultipartUpload, ObjectStoreExt, PutPayload, PutResult, Result, UploadPart};

use super::fake_bucket::{State, Versioning, stored};

#[derive(Debug)]
pub(super) struct FakeUpload {
    name: String,
    parts: Vec<Bytes>,
    inner: Arc<InMemory>,
    state: Arc<State>,
}

impl FakeUpload {
    pub(super) fn new(name: String, inner: Arc<InMemory>, state: Arc<State>) -> FakeUpload {
        FakeUpload {
            name,
            parts: Vec::new(),
            inner,
            state,
        }
    }
}

#[async_trait]
impl MultipartUpload for FakeUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        self.parts.push(Bytes::from(data));
        Box::pin(async { Ok(()) })
    }

    async fn complete(&mut self) -> Result<PutResult> {
        let id = self.state.add(&self.name, false);
        let bytes = std::mem::take(&mut self.parts).concat();
        let mut result = self
            .inner
            .put(&stored(&self.name, &id), PutPayload::from(bytes))
            .await?;
        result.version = (self.state.versioning() != Versioning::Off).then_some(id);
        Ok(result)
    }

    async fn abort(&mut self) -> Result<()> {
        self.parts.clear();
        Ok(())
    }
}
