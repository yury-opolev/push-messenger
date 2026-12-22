//! Streaming the bytes of a copy into the archive. The encrypted bytes go from the attachment
//! store to the object in parts, so a large file takes a few parts of memory. Before the object
//! is made visible, the object is read once more, decrypted. Its encrypted bytes must hash as the
//! bytes that were uploaded, and its plain bytes as the recorded SHA-256. A copy that fails a check
//! is aborted and leaves nothing in the archive.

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
    let mut uploaded = Sha256::new();
    while let Some(part) = body.try_next().await? {
        uploaded.update(&part);
        object.write(&part).await?;
    }
    check.verify(uploaded.finalize().into()).await
}

impl Check<'_> {
    /// Reads the object again, decrypted. The encrypted bytes of that read must be the ones
    /// that were uploaded, `uploaded` being their SHA-256, and the plain bytes must hash as the
    /// row says. So the recorded hash vouches for exactly the bytes in the copy.
    async fn verify(self, uploaded: [u8; 32]) -> Result<(), CopyError> {
        let Check {
            source,
            row,
            envelope,
            dek,
        } = self;
        let (tapped, tap) = source.tapped();
        let plain = tapped
            .open_plain(row, envelope, dek)
            .await?
            .ok_or_else(vanished)?;
        let plain_digest = digest(plain.body).await?;
        let reread = tap.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if <[u8; 32]>::from(reread.clone().finalize()) != uploaded {
            return Err(CopyError::Source(DomainError::Store(
                "the object changed while it was copied".into(),
            )));
        }
        match Hash(plain_digest) == row.sha256 {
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
