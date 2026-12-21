//! Copying one attachment: the encrypted bytes go into the locked archive exactly as they are
//! stored, under a header that holds their data key wrapped for the trail. The lock of the
//! object is checked before the caller removes the copy row, so the byte garbage collector
//! never frees an object whose copy is not locked in.

use push_blob::keys::Envelope;

use super::header::{CopyHeader, decode, encode};
use super::keys::CopyKeys;
use super::source::AttachmentSource;
use super::{CopyError, CopyRow};
use crate::sink::{SinkError, TrailStore};

/// What copying one row came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Copied {
    Done,
    /// The attachment store does not have the object.
    SourceMissing,
}

/// Copies the object of `row`. A copy that exists already must hold the same bytes.
pub async fn copy_one(
    source: &AttachmentSource,
    archive: &TrailStore,
    keys: &CopyKeys,
    row: &CopyRow,
) -> Result<Copied, CopyError> {
    let envelope: Envelope = serde_json::from_str(&row.envelope)
        .map_err(|error| CopyError::Invalid(format!("an envelope: {error}")))?;
    let Some(ciphertext) = source.read(row.object_id).await? else {
        return Ok(Copied::SourceMissing);
    };
    let dek = source.unwrap(&envelope.key).await?;
    let key = keys.wrap(&dek, row).await?;
    let envelope = Envelope { key, ..envelope };
    let header = CopyHeader::new(row.attachment_id, row.sha256, envelope);
    write(archive, &row.object_name(), &header, &ciphertext).await?;
    Ok(Copied::Done)
}

/// Writes the copy and checks its lock. An object of that name must hold the same bytes.
async fn write(
    archive: &TrailStore,
    name: &str,
    header: &CopyHeader,
    ciphertext: &[u8],
) -> Result<(), CopyError> {
    let attempt = archive.attempt();
    match attempt.create(name, encode(header, ciphertext)?).await {
        Ok(()) => {}
        Err(SinkError::Exists(_)) => same_bytes(&attempt, name, header, ciphertext).await?,
        Err(error) => return Err(error.into()),
    }
    Ok(attempt.sync(name).await?)
}

/// A copy that a crashed run wrote: its bytes and its attachment must be the ones to copy.
async fn same_bytes(
    attempt: &TrailStore,
    name: &str,
    header: &CopyHeader,
    ciphertext: &[u8],
) -> Result<(), CopyError> {
    let existing = attempt
        .read(name)
        .await?
        .ok_or_else(|| CopyError::Invalid(format!("{name} is missing after it exists")))?;
    let (found, bytes) = decode(&existing).map_err(|_| CopyError::Differs(name.to_string()))?;
    match found.attachment_id == header.attachment_id && bytes == ciphertext {
        true => Ok(()),
        false => Err(CopyError::Differs(name.to_string())),
    }
}
