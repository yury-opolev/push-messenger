//! Copying one attachment: the encrypted bytes go into the locked archive exactly as they are
//! stored, under a header that holds their data key wrapped for the trail. The lock of the
//! object is checked before the caller removes the copy row, so the byte garbage collector
//! never frees an object whose copy is not locked in.

use push_blob::keys::Envelope;
use sha2::{Digest, Sha256};

use super::header::{CopyHeader, decode, header_line};
use super::keys::CopyKeys;
use super::source::{AttachmentSource, append_body};
use super::{CopyError, CopyRow};
use crate::sink::{SinkError, TrailStore};

/// What copying one row came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Copied {
    Done,
    /// The attachment store does not have the object.
    SourceMissing,
}

/// Copies the object of `row`. A copy that exists already must hold the same bytes. The
/// encrypted bytes are read into the one buffer that is written, so a large file takes about its
/// own size in memory.
pub async fn copy_one(
    source: &AttachmentSource,
    archive: &TrailStore,
    keys: &CopyKeys,
    row: &CopyRow,
) -> Result<Copied, CopyError> {
    let envelope: Envelope = serde_json::from_str(&row.envelope)
        .map_err(|error| CopyError::Invalid(format!("an envelope: {error}")))?;
    let Some(read) = source.open(row.object_id).await? else {
        return Ok(Copied::SourceMissing);
    };
    let dek = source.unwrap(&envelope.key).await?;
    let key = keys.wrap(&dek, row).await?;
    let envelope = Envelope { key, ..envelope };
    let header = CopyHeader::new(row.attachment_id, row.sha256, envelope);
    let line = header_line(&header)?;
    let offset = line.len();
    let object = append_body(read, line).await?;
    let digest = Sha256::digest(&object[offset..]);
    write(archive, &row.object_name(), &header, object, digest.into()).await?;
    Ok(Copied::Done)
}

/// Writes the copy and checks its lock. An object of that name must hold the same bytes, which
/// `digest` is the SHA-256 of.
async fn write(
    archive: &TrailStore,
    name: &str,
    header: &CopyHeader,
    object: Vec<u8>,
    digest: [u8; 32],
) -> Result<(), CopyError> {
    let attempt = archive.attempt();
    match attempt.create(name, object).await {
        Ok(()) => {}
        Err(SinkError::Exists(_)) => same_bytes(&attempt, name, header, digest).await?,
        Err(error) => return Err(error.into()),
    }
    Ok(attempt.sync(name).await?)
}

/// A copy that a crashed run wrote: its bytes and its attachment must be the ones to copy.
async fn same_bytes(
    attempt: &TrailStore,
    name: &str,
    header: &CopyHeader,
    digest: [u8; 32],
) -> Result<(), CopyError> {
    let existing = attempt
        .read(name)
        .await?
        .ok_or_else(|| CopyError::Invalid(format!("{name} is missing after it exists")))?;
    let (found, bytes) = decode(&existing).map_err(|_| CopyError::Differs(name.to_string()))?;
    let same = found.attachment_id == header.attachment_id
        && <[u8; 32]>::from(Sha256::digest(bytes)) == digest;
    match same {
        true => Ok(()),
        false => Err(CopyError::Differs(name.to_string())),
    }
}
