//! The wire form of a fake stored upload.

use push_proto::id_bytes;
use push_proto::v1::Attachment;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::FAKE_THUMBNAIL;

/// The 1×1 image the fake server answers with for the upload `id`.
pub(super) fn attachment(id: Uuid, media_type: &str, bytes: &[u8]) -> Attachment {
    Attachment {
        attachment_id: id_bytes(id),
        media_type: media_type.to_owned(),
        size: bytes.len() as u64,
        width: 1,
        height: 1,
        thumbnail: FAKE_THUMBNAIL.to_vec(),
        sha256: Sha256::digest(bytes).to_vec(),
        ..Attachment::default()
    }
}
