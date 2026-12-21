//! Opening a copy for an export: the encrypted bytes are read from the archive, their data key
//! is unwrapped, and the bytes are decrypted and checked against the SHA-256 that the record of
//! the send holds.

use std::sync::Arc;

use bytes::Bytes;
use futures_util::{TryStreamExt, stream};
use push_audit::Hash;
use push_blob::encryption::{DEFAULT_SEGMENT_BYTES, EncryptedBlobStore};
use push_blob::memory::MemoryBlobStore;
use push_domain::{AttachmentId, BlobStore};
use sha2::{Digest, Sha256};

use super::CopyError;
use super::header::decode;
use super::keys::{CopyKeys, FixedKey, Unwrapped};
use crate::sink::{Availability, TrailStore};

/// What an export finds of a copy.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// The plain bytes, whose SHA-256 is the recorded one.
    Bytes(Vec<u8>),
    /// The copy is not in the archive yet.
    Pending,
    /// The copy is in the archive tier and was asked back.
    Rehydrating,
    /// The sender's data key was destroyed: the bytes are gone for good.
    Unrecoverable(String),
}

/// Opens the copy `object`, whose bytes must hash to `recorded`.
pub async fn open_copy(
    archive: &TrailStore,
    keys: &CopyKeys,
    object: &str,
    recorded: Hash,
) -> Result<Found, CopyError> {
    if archive.availability(object).await? != Availability::Readable {
        return Ok(Found::Rehydrating);
    }
    let Some(stored) = archive.read(object).await? else {
        return Ok(Found::Pending);
    };
    let (header, ciphertext) = decode(&stored)?;
    if header.sha256 != recorded {
        return Err(CopyError::Invalid(format!(
            "{object} is not the recorded copy"
        )));
    }
    let dek = match keys.open(&header.envelope.key).await {
        Ok(dek) => dek,
        Err(Unwrapped::Gone(reason)) => return Ok(Found::Unrecoverable(reason)),
        Err(Unwrapped::Failed(reason)) => return Err(CopyError::Invalid(reason)),
    };
    let id = AttachmentId(header.attachment_id);
    let inner = Arc::new(MemoryBlobStore::default());
    let owned = Bytes::copy_from_slice(ciphertext);
    let body = Box::pin(stream::once(async move { Ok(owned) }));
    inner.put(id, body, ciphertext.len() as u64).await?;
    let plain = EncryptedBlobStore::new(inner, Arc::new(FixedKey(dek)), DEFAULT_SEGMENT_BYTES)?;
    let read = plain
        .get(id, &header.envelope, None)
        .await?
        .ok_or_else(|| CopyError::Invalid(format!("{object} cannot be read")))?;
    let parts: Vec<Bytes> = read.body.try_collect().await?;
    let bytes = parts.concat();
    match Hash(Sha256::digest(&bytes).into()) == recorded {
        true => Ok(Found::Bytes(bytes)),
        false => Err(CopyError::Invalid(format!(
            "{object} does not hash as recorded"
        ))),
    }
}
