//! Objects written as a stream of parts, so that a large export never sits in memory as one
//! file. An object written empty is created plainly, because a store may refuse a multipart
//! upload with no parts.

use object_store::path::Path;
use object_store::{ObjectStoreExt, WriteMultipart};

use super::{SinkError, TrailStore};

/// The most parts of an object that are uploading at once.
const MAX_QUEUED_PARTS: usize = 4;

/// An object being written. It is visible only after [`StreamedObject::finish`], which pins
/// and holds its version as [`TrailStore::create`] does.
pub struct StreamedObject {
    store: TrailStore,
    name: String,
    upload: WriteMultipart,
    written: u64,
}

impl TrailStore {
    /// Starts a new object that is written in parts. Its name must not be in use: a stream
    /// does not check, so callers name objects by a fresh id.
    pub async fn create_streamed(&self, name: &str) -> Result<StreamedObject, SinkError> {
        let upload = self.objects.put_multipart(&Path::from(name)).await?;
        Ok(StreamedObject {
            store: self.clone(),
            name: name.to_string(),
            upload: WriteMultipart::new(upload),
            written: 0,
        })
    }
}

impl StreamedObject {
    /// Queues bytes for upload. It first waits until at most `MAX_QUEUED_PARTS` parts are in
    /// flight, so a slow store cannot make the queue grow without bound.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        self.upload.wait_for_capacity(MAX_QUEUED_PARTS).await?;
        self.upload.write(bytes);
        self.written += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        Ok(())
    }

    /// Completes the object and makes it durable.
    pub async fn finish(self) -> Result<(), SinkError> {
        let StreamedObject {
            store,
            name,
            upload,
            written,
        } = self;
        if written == 0 {
            let _ = upload.abort().await;
            return store.create(&name, Vec::new()).await;
        }
        let result = upload.finish().await?;
        store.settle(&name, result.version.as_deref()).await
    }

    /// Gives up the object. Nothing of it stays visible.
    pub async fn abort(self) {
        let _ = self.upload.abort().await;
    }
}

#[cfg(test)]
mod tests;
