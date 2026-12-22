//! File uploads (docs/attachments.md): a file is stored as it was sent, after its digest, its
//! type and its SHA-256 passed. A refusal stores nothing.

use push_domain::{Attachment, AttachmentId, DomainError, FileMeta, StorageLimit};
use push_media::files::{
    Decision, Detected, MAX_HEAD_BYTES, detect, reconciled, sanitize_file_name,
};
use push_proto::internal::v1::{UploadReply, UploadStart};
use sha2::{Digest, Sha256};
use tonic::Status;

use super::upload::{Admitted, Stored};
use super::*;

/// Why an upload was refused after its body arrived. The messages are what the gateway tells
/// apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    DigestRequired,
    DigestMismatch,
    TypeNotAllowed,
    Blocked,
}

impl From<Refusal> for Status {
    fn from(refusal: Refusal) -> Self {
        let (error, message) = match refusal {
            Refusal::DigestRequired => (ErrorCode::Invalid, "digest required"),
            Refusal::DigestMismatch => (ErrorCode::Invalid, "digest mismatch"),
            Refusal::TypeNotAllowed => (ErrorCode::Invalid, "type not allowed"),
            Refusal::Blocked => (ErrorCode::AttachmentBlocked, "blocked content"),
        };
        refused(Code::InvalidArgument, error, message)
    }
}

/// Whether the SHA-256 and the size the client declared are those of the body. A missing
/// digest is refused when `required`.
pub(super) fn check_digest(
    start: &UploadStart,
    sha256: &[u8],
    size: u64,
    required: bool,
) -> Result<(), Refusal> {
    if start.declared_size != 0 && start.declared_size != size {
        return Err(Refusal::DigestMismatch);
    }
    match start.content_sha256.as_slice() {
        [] if required => Err(Refusal::DigestRequired),
        [] => Ok(()),
        declared if declared == sha256 => Ok(()),
        _ => Err(Refusal::DigestMismatch),
    }
}

/// The type that is stored for the file, when the policy and the blocklist take it. The policy
/// decides on the type after the declared type and the name refined it, so plain text named
/// like a script is a script. `head` is the first bytes; the detector reads at most
/// [`MAX_HEAD_BYTES`] of them.
pub(super) fn check_content(
    files: &crate::FilesConfig,
    blocklist: &crate::HashBlocklist,
    start: &UploadStart,
    head: &[u8],
    sha256: &[u8],
) -> Result<Detected, Refusal> {
    let detected = detect(&head[..head.len().min(MAX_HEAD_BYTES)]);
    let name = sanitize_file_name(&start.file_name);
    let declared = Some(start.declared_type.as_str()).filter(|declared| !declared.is_empty());
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    let detected = reconciled(detected, declared, extension);
    if files.policy.decide(&detected) != Decision::Allow {
        return Err(Refusal::TypeNotAllowed);
    }
    if blocklist.contains(sha256) {
        return Err(Refusal::Blocked);
    }
    Ok(detected)
}

/// The body and its SHA-256, hashed off the async threads.
async fn hashed(body: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>), Status> {
    tokio::task::spawn_blocking(move || {
        let sha256 = Sha256::digest(&body).to_vec();
        (body, sha256)
    })
    .await
    .map_err(|_| Status::internal("the file could not be processed"))
}

/// What a checked file's type and row are made of; `detected` is the reconciled type.
pub(super) struct Checked<'a> {
    pub(super) detected: Detected,
    pub(super) sha256: Vec<u8>,
    pub(super) size: u64,
    pub(super) start: &'a UploadStart,
}

impl Checked<'_> {
    /// The row and the file side of the file, under its cleaned name.
    pub(super) fn rows(
        self,
        id: AttachmentId,
        uploader: UserId,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> (Attachment, FileMeta) {
        let name = sanitize_file_name(&self.start.file_name);
        let attachment = Attachment {
            id,
            uploader,
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: self.detected.media_type.to_owned(),
            size: self.size,
            width: 0,
            height: 0,
            sha256: self.sha256.clone(),
            thumbnail: Vec::new(),
            created_at,
            claimed_at: None,
            file: FileMeta::default(),
        };
        let meta = FileMeta {
            kind: push_domain::AttachmentKind::File,
            file_name: name,
            upload_sha256: Some(self.sha256),
            ..FileMeta::default()
        };
        (attachment, meta)
    }
}

impl<S, C, N> AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// Stores a file: its digest and size as declared, its type by the policy, its hash
    /// against the blocklist, and the room it takes against the storage quota. The bytes are
    /// stored as they came, under the cleaned name; the stored type is the detected one.
    pub(super) async fn accept_file(
        &self,
        start: &UploadStart,
        admitted: &Admitted,
        body: Vec<u8>,
    ) -> Result<UploadReply, Status> {
        let settings = self.settings()?;
        let (body, sha256) = hashed(body).await?;
        let size = body.len() as u64;
        check_digest(start, &sha256, size, settings.files.require_upload_digest)?;
        let detected = check_content(&settings.files, &settings.blocklist, start, &body, &sha256)?;
        self.check_room(admitted.user, size).await?;
        let checked = Checked {
            detected,
            sha256,
            size,
            start,
        };
        let (attachment, meta) = checked.rows(
            AttachmentId(uuid::Uuid::new_v4()),
            admitted.user,
            self.messaging.now(),
        );
        let stored = Stored {
            attachment,
            meta,
            body: prost::bytes::Bytes::from(body),
            received: size,
        };
        self.store_upload(admitted, stored).await
    }

    /// Refuses a file that cannot fit the user's storage before its bytes are written; the
    /// store checks again, under the user's lock, when it adds the row.
    pub(super) async fn check_room(&self, user: UserId, size: u64) -> Result<(), Status> {
        let storage = self.settings()?.files.storage;
        let used = (self.messaging.attachment_store())
            .storage_used(user)
            .await
            .map_err(domain_error)?;
        storage.check_storage(used, size).map_err(|remaining| {
            domain_error(DomainError::StorageExceeded {
                limit: StorageLimit::Total,
                remaining,
            })
        })
    }
}

#[cfg(test)]
pub(super) mod tests;
