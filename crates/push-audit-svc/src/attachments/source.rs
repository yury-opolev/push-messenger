//! Where the attachment bytes are read from: the object store that message-svc writes, with the
//! attachment key, which here only unwraps. Both come from the `PUSH_ATTACHMENT_STORE_*` and
//! `PUSH_ATTACHMENT_KEY_*` settings that message-svc reads.

use std::collections::BTreeMap;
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

/// The settings that name the attachment store and key, and the identity that reaches them.
const NAMES: [&str; 34] = [
    "PUSH_ATTACHMENT_KEY_ID",
    "PUSH_ATTACHMENT_KEY_UNWRAP_IDS",
    "PUSH_ATTACHMENT_KEK_MIN_RSA_BITS",
    "PUSH_ATTACHMENT_STORE_PREFIX",
    "PUSH_ATTACHMENT_STORE_ALLOW_HTTP",
    "PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT",
    "PUSH_ATTACHMENT_STORE_AZURE_ENDPOINT",
    "PUSH_ATTACHMENT_STORE_AZURE_ALLOW_HTTP",
    "PUSH_ATTACHMENT_STORE_S3_ACCESS_KEY_FILE",
    "PUSH_ATTACHMENT_STORE_S3_ALLOW_HTTP",
    "PUSH_ATTACHMENT_STORE_S3_ENDPOINT",
    "PUSH_ATTACHMENT_STORE_S3_PATH_STYLE",
    "PUSH_ATTACHMENT_STORE_S3_REGION",
    "PUSH_ATTACHMENT_STORE_S3_SECRET_KEY_FILE",
    "PUSH_ATTACHMENT_STORE_S3_SESSION_TOKEN_FILE",
    "PUSH_ATTACHMENT_AZURE_ACCOUNT",
    "PUSH_ATTACHMENT_AZURE_ENDPOINT",
    "PUSH_ATTACHMENT_AZURE_ALLOW_HTTP",
    "PUSH_ATTACHMENT_S3_ACCESS_KEY_FILE",
    "PUSH_ATTACHMENT_S3_ALLOW_HTTP",
    "PUSH_ATTACHMENT_S3_ENDPOINT",
    "PUSH_ATTACHMENT_S3_PATH_STYLE",
    "PUSH_ATTACHMENT_S3_REGION",
    "PUSH_ATTACHMENT_S3_SECRET_KEY_FILE",
    "PUSH_ATTACHMENT_S3_SESSION_TOKEN_FILE",
    "AWS_CONFIG_FILE",
    "AWS_DEFAULT_REGION",
    "AWS_REGION",
    "AWS_ROLE_ARN",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AZURE_CLIENT_ID",
    "AZURE_FEDERATED_TOKEN_FILE",
    "AZURE_TENANT_ID",
    "GOOGLE_APPLICATION_CREDENTIALS",
];

/// The attachment settings as they were at start. Opening the source can fail, for example when
/// the identity may not read the key, so it waits until a copy is due.
#[derive(Clone, Debug)]
pub struct SourceSettings(BTreeMap<String, String>);

impl SourceSettings {
    /// The settings in `lookup`. `None` when no attachment store is set: there is then nothing
    /// to copy from.
    pub fn from_lookup(lookup: &(dyn Fn(&str) -> Option<String> + Sync)) -> Option<SourceSettings> {
        lookup(STORE_URL).filter(|url| !url.trim().is_empty())?;
        let named = [STORE_URL, PROVIDER, KEY_FILE, KEY_FILE_SECONDARY];
        let kept = named.iter().chain(NAMES.iter());
        let values = kept.filter_map(|name| Some((name.to_string(), lookup(name)?)));
        Some(SourceSettings(values.collect()))
    }

    /// Opens the store and the key.
    pub async fn open(&self) -> Result<AttachmentSource, CopyError> {
        let named = |name: &str| self.0.get(name).cloned();
        let blobs = BlobConfig::from_lookup(&named)?.build().await?;
        let keys = attachment_key(&named).await?;
        Ok(AttachmentSource::new(Arc::new(blobs), keys))
    }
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

    /// Opens the source that `lookup` describes. `None` when no attachment store is set.
    pub async fn from_lookup(
        lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<Option<AttachmentSource>, CopyError> {
        match SourceSettings::from_lookup(lookup) {
            Some(settings) => settings.open().await.map(Some),
            None => Ok(None),
        }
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
