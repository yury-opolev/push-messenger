//! Opening a copy for an export: the encrypted bytes are read from the archive as a stream, their
//! data key is unwrapped, and the bytes are decrypted segment by segment. The plain stream is
//! checked against the SHA-256 that the record of the send holds as it is read: its last read
//! fails when the bytes do not hash as recorded.

use std::sync::Arc;

use futures_util::{TryStreamExt, stream};
use push_audit::Hash;
use push_blob::encryption::{DEFAULT_SEGMENT_BYTES, EncryptedBlobStore};
use push_domain::{AttachmentId, ByteStream, DomainError};
use sha2::{Digest, Sha256};

use super::CopyError;
use super::archived::Archived;
use super::keys::{CopyKeys, FixedKey, Unwrapped};
use crate::sink::{Availability, TrailStore};

/// The plain bytes of a copy, read as they are used.
pub struct Plain {
    pub body: ByteStream,
}

/// What an export finds of a copy.
pub enum Found {
    /// The plain bytes, whose SHA-256 is the recorded one. A read that does not end well means
    /// they are not.
    Plain(Plain),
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
    let Some(archived) = Archived::open(archive, object).await? else {
        return Ok(Found::Pending);
    };
    if archived.header.sha256 != recorded {
        return Err(CopyError::Invalid(format!(
            "{object} is not the recorded copy"
        )));
    }
    let dek = match keys.open(&archived.header.envelope.key).await {
        Ok(dek) => dek,
        Err(Unwrapped::Gone(reason)) => return Ok(Found::Unrecoverable(reason)),
        Err(Unwrapped::Failed(reason)) => return Err(CopyError::Invalid(reason)),
    };
    let id = AttachmentId(archived.header.attachment_id);
    let envelope = archived.header.envelope.clone();
    let plain = EncryptedBlobStore::new(
        Arc::new(archived),
        Arc::new(FixedKey(dek)),
        DEFAULT_SEGMENT_BYTES,
    )?;
    let read = plain
        .get(id, &envelope, None)
        .await?
        .ok_or_else(|| CopyError::Invalid(format!("{object} cannot be read")))?;
    let body = verified(read.body, recorded, object.to_string());
    Ok(Found::Plain(Plain { body }))
}

/// `body`, whose end is an error when the bytes of the stream do not hash as `recorded`.
fn verified(body: ByteStream, recorded: Hash, object: String) -> ByteStream {
    let state = (body, Sha256::new());
    let checked = stream::try_unfold(state, move |(mut body, mut hasher)| {
        let object = object.clone();
        async move {
            let Some(part) = body.try_next().await? else {
                return match Hash(hasher.finalize().into()) == recorded {
                    true => Ok(None),
                    false => Err(DomainError::Store(format!(
                        "{object} does not hash as recorded"
                    ))),
                };
            };
            hasher.update(&part);
            Ok(Some((part, (body, hasher))))
        }
    });
    Box::pin(checked)
}

#[cfg(test)]
mod tests;
