//! Streaming the bytes of a copy into the archive. The encrypted bytes go from the attachment
//! store to the object in parts, so a large file takes a few parts of memory. Before the object
//! is made visible, the plain bytes are read once more, decrypted, and their SHA-256 must be the
//! recorded one. A copy that fails the check is aborted and leaves nothing in the archive.

use bytes::Bytes;
use futures_util::{Stream, TryStreamExt};
use push_audit::Hash;
use push_blob::keys::{Dek, Envelope};
use push_domain::{ByteStream, DomainError};
use sha2::{Digest, Sha256};

use super::source::AttachmentSource;
use super::{CopyError, CopyRow};
use crate::sink::{StreamedObject, TrailStore};

/// What the plain bytes of a copy are checked against, and what opens them.
pub struct Check<'copy> {
    pub source: &'copy AttachmentSource,
    pub row: &'copy CopyRow,
    /// The envelope as the attachment store holds it.
    pub envelope: &'copy Envelope,
    pub dek: Dek,
}

/// The SHA-256 of the bytes of `body`, read part by part.
pub async fn digest<E>(
    mut body: impl Stream<Item = Result<Bytes, E>> + Unpin,
) -> Result<[u8; 32], CopyError>
where
    CopyError: From<E>,
{
    let mut hasher = Sha256::new();
    while let Some(part) = body.try_next().await? {
        hasher.update(&part);
    }
    Ok(hasher.finalize().into())
}

/// Writes a new object `name`: `line`, then `body`, if the plain bytes check out.
pub async fn write_new(
    archive: &TrailStore,
    name: &str,
    line: &[u8],
    body: ByteStream,
    check: Check<'_>,
) -> Result<(), CopyError> {
    let mut object = archive.create_streamed(name).await?;
    match fill(&mut object, line, body, check).await {
        Ok(()) => Ok(object.finish().await?),
        Err(error) => {
            object.abort().await;
            Err(error)
        }
    }
}

async fn fill(
    object: &mut StreamedObject,
    line: &[u8],
    mut body: ByteStream,
    check: Check<'_>,
) -> Result<(), CopyError> {
    object.write(line).await?;
    while let Some(part) = body.try_next().await? {
        object.write(&part).await?;
    }
    check.verify().await
}

impl Check<'_> {
    /// Reads the plain bytes of the object and compares their SHA-256 with the recorded one.
    async fn verify(self) -> Result<(), CopyError> {
        let Check {
            source,
            row,
            envelope,
            dek,
        } = self;
        let plain = source
            .open_plain(row, envelope, dek)
            .await?
            .ok_or_else(vanished)?;
        match Hash(digest(plain.body).await?) == row.sha256 {
            true => Ok(()),
            false => Err(CopyError::Invalid(format!(
                "{} does not hash as recorded",
                row.object_name()
            ))),
        }
    }
}

fn vanished() -> CopyError {
    CopyError::Source(DomainError::Store(
        "the object left the attachment store".into(),
    ))
}
