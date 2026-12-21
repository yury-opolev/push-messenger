//! Objects written as a stream of parts, so that a large export never sits in memory as one
//! file. An object written empty is created plainly, because a store may refuse a multipart
//! upload with no parts.

use object_store::path::Path;
use object_store::{ObjectStoreExt, WriteMultipart};

use super::{SinkError, TrailStore};

/// An object being written. It is visible only after [`StreamedObject::finish`].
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
    pub fn write(&mut self, bytes: &[u8]) {
        self.upload.write(bytes);
        self.written += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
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
        upload.finish().await?;
        store.synced(&name, true).await
    }

    /// Gives up the object. Nothing of it stays visible.
    pub async fn abort(self) {
        let _ = self.upload.abort().await;
    }
}

#[cfg(test)]
mod tests;
