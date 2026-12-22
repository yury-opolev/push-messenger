//! What a record keeps of an attachment's bytes (C23). With `attachments: bytes`, sending a
//! message queues the copy of the encrypted object in the same transaction. The record names
//! the archive object that will hold the copy. The sink writer makes it later, and message-svc
//! never holds the key that opens it.

use chrono::{DateTime, Utc};
use push_audit::AttachmentMode;
use push_audit::Hash;
use push_audit::record::Day;
use push_audit::record::chat::AttachmentProof;

use crate::attachments::Attachment;
use crate::error::DomainResult;
use crate::ids::AttachmentId;
use crate::store::Tx;

/// The day and time of the record that asks for a copy.
#[derive(Clone, Copy, Debug)]
pub(super) struct Copying {
    pub day: Day,
    pub at: DateTime<Utc>,
}

/// The archive object that holds the copy of an attachment queued on `day`.
pub fn object_name(day: Day, attachment: AttachmentId) -> String {
    format!("attachments/{day}/{}", attachment.0)
}

/// The proof a record keeps of `attachment` under `mode`. `Bytes` queues the copy when the
/// record is the one that stores the attachment (`copying`), and falls back to the hash when
/// there is nothing to copy: the bytes are not in an encrypted object store. Without a
/// digest there is no proof but the metadata.
pub(super) async fn proof<T: Tx>(
    tx: &mut T,
    mode: AttachmentMode,
    attachment: &Attachment,
    copying: Option<Copying>,
) -> DomainResult<AttachmentProof> {
    let Ok(digest) = <[u8; 32]>::try_from(attachment.sha256.as_slice()) else {
        return Ok(AttachmentProof::Metadata);
    };
    let sha256 = Hash(digest);
    let proof = match (mode, copying) {
        (AttachmentMode::Metadata, _) => AttachmentProof::Metadata,
        (AttachmentMode::Bytes, Some(Copying { day, at })) => {
            match tx.queue_attachment_copy(attachment.id, day, at).await? {
                true => AttachmentProof::Bytes {
                    sha256,
                    object: object_name(day, attachment.id),
                },
                false => AttachmentProof::Hash(sha256),
            }
        }
        _ => AttachmentProof::Hash(sha256),
    };
    Ok(proof)
}
