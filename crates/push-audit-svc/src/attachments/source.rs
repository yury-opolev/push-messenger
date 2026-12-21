//! Where the attachment bytes are read from: the object store that message-svc writes, with the
//! attachment key, which here only unwraps. Both come from the `PUSH_ATTACHMENT_STORE_*` and
//! `PUSH_ATTACHMENT_KEY_*` settings that message-svc reads.

use std::path::Path;
use std::sync::Arc;

use futures_util::TryStreamExt;
use push_blob::config::BlobConfig;
use push_blob::keys::{Dek, KeyWrapper, LocalKeyWrapper, WrappedKey};
use push_domain::{AttachmentId, BlobStore};
use uuid::Uuid;

use super::CopyError;
use super::keys::UnwrapOnly;

const STORE_URL: &str = "PUSH_ATTACHMENT_STORE_URL";
const PROVIDER: &str = "PUSH_ATTACHMENT_KEY_PROVIDER";
const KEY_FILE: &str = "PUSH_ATTACHMENT_KEY_FILE";
const KEY_FILE_SECONDARY: &str = "PUSH_ATTACHMENT_KEY_FILE_SECONDARY";

/// The attachment store and the key that opens its objects' envelopes.
#[derive(Clone)]
pub struct AttachmentSource {
    blobs: Arc<dyn BlobStore>,
    keys: Arc<dyn KeyWrapper>,
}

impl AttachmentSource {
    /// A source that reads `blobs` and unwraps with `keys`. It never wraps.
    pub fn new(blobs: Arc<dyn BlobStore>, keys: Arc<dyn KeyWrapper>) -> AttachmentSource {
        AttachmentSource {
            blobs,
            keys: Arc::new(UnwrapOnly(keys)),
        }
    }

    /// Opens the source that `lookup` describes. `None` when no attachment store is set:
    /// there is then nothing to copy from.
    pub async fn from_lookup(
        lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<Option<AttachmentSource>, CopyError> {
        if lookup(STORE_URL).is_none_or(|url| url.trim().is_empty()) {
            return Ok(None);
        }
        let named = |name: &str| lookup(name);
        let blobs = BlobConfig::from_lookup(&named)?.build().await?;
        let keys = attachment_key(lookup).await?;
        Ok(Some(AttachmentSource::new(Arc::new(blobs), keys)))
    }

    /// The encrypted bytes of the object, or `None` when the store does not have it.
    pub async fn read(&self, object: Uuid) -> Result<Option<Vec<u8>>, CopyError> {
        let Some(read) = self.blobs.get(AttachmentId(object), None).await? else {
            return Ok(None);
        };
        let parts: Vec<bytes::Bytes> = read.body.try_collect().await?;
        Ok(Some(parts.concat()))
    }

    /// The data key of an object, from the key its envelope holds.
    pub async fn unwrap(&self, key: &WrappedKey) -> Result<Dek, CopyError> {
        Ok(self.keys.unwrap(key).await?)
    }
}

async fn attachment_key(
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<Arc<dyn KeyWrapper>, CopyError> {
    let get = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
    match get(PROVIDER).as_deref() {
        Some("local") => {
            let primary = get(KEY_FILE).ok_or_else(|| missing(KEY_FILE))?;
            let secondary = get(KEY_FILE_SECONDARY);
            let secondary = secondary.as_deref().map(Path::new);
            let wrapper = LocalKeyWrapper::from_files(Path::new(&primary), secondary)?;
            Ok(Arc::new(wrapper))
        }
        Some(_) => {
            let named = |name: &str| lookup(name);
            Ok(push_blob::cloud_keys::build(&named).await?)
        }
        None => Err(missing(PROVIDER)),
    }
}

fn missing(name: &str) -> CopyError {
    CopyError::Invalid(format!("{name} must be set to copy attachment bytes"))
}

#[cfg(test)]
mod tests;
