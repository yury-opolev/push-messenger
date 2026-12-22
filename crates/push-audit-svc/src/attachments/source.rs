//! Where the attachment bytes are read from: the object store that message-svc writes, with the
//! attachment key, which here only unwraps. Both come from the `PUSH_ATTACHMENT_STORE_*` and
//! `PUSH_ATTACHMENT_KEY_*` settings that message-svc reads.

use std::path::Path;
use std::sync::Arc;

use futures_util::TryStreamExt;
use push_blob::config::BlobConfig;
use push_blob::keys::{Dek, KeyWrapper, LocalKeyWrapper, WrappedKey};
use push_domain::{AttachmentId, BlobRead, BlobStore};
use uuid::Uuid;

use super::CopyError;
use super::keys::UnwrapOnly;

const STORE_URL: &str = "PUSH_ATTACHMENT_STORE_URL";
const PROVIDER: &str = "PUSH_ATTACHMENT_KEY_PROVIDER";
const KEY_FILE: &str = "PUSH_ATTACHMENT_KEY_FILE";
const KEY_FILE_SECONDARY: &str = "PUSH_ATTACHMENT_KEY_FILE_SECONDARY";

/// Reads a setting from the live environment of the process.
pub type Live = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Where the attachment store and key are, and how to open them. The settings are read when the
/// source is opened, from the live environment, so identity variables such as
/// `AZURE_AUTHORITY_HOST` or `AWS_CONTAINER_CREDENTIALS_FULL_URI` reach the clients as they do
/// in message-svc. Opening can fail, for example when the identity may not read the key, so it
/// waits until a copy is due.
#[derive(Clone)]
pub struct SourceSettings {
    live: Live,
}

impl SourceSettings {
    /// The settings of a service whose start settings are `lookup`. `None` when no attachment
    /// store is set: there is then nothing to copy from.
    pub fn from_lookup(lookup: &(dyn Fn(&str) -> Option<String> + Sync)) -> Option<SourceSettings> {
        SourceSettings::with_live(lookup, Arc::new(|name| std::env::var(name).ok()))
    }

    /// The same, reading the settings of a later open from `live`.
    pub fn with_live(
        start: &(dyn Fn(&str) -> Option<String> + Sync),
        live: Live,
    ) -> Option<SourceSettings> {
        start(STORE_URL).filter(|url| !url.trim().is_empty())?;
        Some(SourceSettings { live })
    }

    /// Opens the store and the key.
    pub async fn open(&self) -> Result<AttachmentSource, CopyError> {
        let named = |name: &str| (self.live)(name);
        let blobs = BlobConfig::from_lookup(&named)?.build().await?;
        let keys = attachment_key(&named).await?;
        Ok(AttachmentSource::new(Arc::new(blobs), keys))
    }
}
/// Appends the bytes of `read` to `out`, which holds what comes before them. The result is the only
/// copy of the bytes in memory, however large the object is.
pub async fn append_body(read: BlobRead, mut out: Vec<u8>) -> Result<Vec<u8>, CopyError> {
    out.reserve(usize::try_from(read.size).unwrap_or(0));
    let mut body = read.body;
    while let Some(part) = body.try_next().await? {
        out.extend_from_slice(&part);
    }
    Ok(out)
}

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

    /// The encrypted bytes of the object as a stream, or `None` when the store does not have it.
    pub async fn open(&self, object: Uuid) -> Result<Option<BlobRead>, CopyError> {
        Ok(self.blobs.get(AttachmentId(object), None).await?)
    }

    /// The data key of an object, from the key its envelope holds.
    pub async fn unwrap(&self, key: &WrappedKey) -> Result<Dek, CopyError> {
        Ok(self.keys.unwrap(key).await?)
    }
}

async fn attachment_key(
    lookup: &impl Fn(&str) -> Option<String>,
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
        Some(_) => Ok(push_blob::cloud_keys::build(lookup).await?),
        None => Err(missing(PROVIDER)),
    }
}

fn missing(name: &str) -> CopyError {
    CopyError::Invalid(format!("{name} must be set to copy attachment bytes"))
}

#[cfg(test)]
mod tests;
