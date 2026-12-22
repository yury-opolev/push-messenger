//! Copying one attachment: the encrypted bytes go into the locked archive exactly as they are
//! stored, under a header that holds their data key wrapped for the trail. They are streamed
//! from the attachment store, so a large file takes a few parts of memory. The lock of the
//! object is checked before the caller removes the copy row, so the byte garbage collector
//! never frees an object whose copy is not locked in.

use push_blob::keys::Envelope;
use push_domain::ByteStream;

use super::archived::Archived;
use super::header::{CopyHeader, header_line};
use super::keys::CopyKeys;
use super::source::AttachmentSource;
use super::stream::{Check, digest, write_new};
use super::{CopyError, CopyRow};
use crate::sink::TrailStore;

/// What copying one row came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Copied {
    Done,
    /// The attachment store does not have the object.
    SourceMissing,
}

/// Copies the object of `row`. A copy that exists already must hold the same bytes. A new copy
/// is made visible only when the bytes that were uploaded decrypt to bytes that hash as the row
/// says. The check reads the object a second time and compares what it reads with the upload.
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
    let wrapped = Envelope {
        key,
        ..envelope.clone()
    };
    let header = CopyHeader::new(row.attachment_id, row.sha256, wrapped);
    let name = row.object_name();
    let attempt = archive.attempt();
    if attempt.exists(&name).await? {
        same_bytes(&attempt, &name, &header, read.body).await?;
    } else {
        let check = Check {
            source,
            row,
            envelope: &envelope,
            dek,
        };
        write_new(&attempt, &name, &header_line(&header)?, read.body, check).await?;
    }
    attempt.sync(&name).await?;
    // A rival write leaves a second version, which makes the copy unreadable: keep the row.
    attempt.exists(&name).await?;
    Ok(Copied::Done)
}

/// A copy that a crashed run wrote: its attachment and its encrypted bytes, which `source` is
/// the stream of, must be the ones to copy.
async fn same_bytes(
    attempt: &TrailStore,
    name: &str,
    header: &CopyHeader,
    source: ByteStream,
) -> Result<(), CopyError> {
    let differs = || CopyError::Differs(name.to_string());
    let existing = Archived::open(attempt, name)
        .await
        .map_err(|error| match error {
            CopyError::Invalid(_) => differs(),
            other => other,
        })?;
    let stored = match &existing {
        Some(copy) if copy.header.attachment_id == header.attachment_id => copy,
        _ => return Err(differs()),
    };
    let bytes = stored.ciphertext(None).await?.ok_or_else(differs)?;
    match digest(bytes.body).await? == digest(source).await? {
        true => Ok(()),
        false => Err(differs()),
    }
}
