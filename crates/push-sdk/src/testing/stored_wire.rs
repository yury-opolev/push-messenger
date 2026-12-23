//! The wire form of a fake stored upload.

use push_proto::id_bytes;
use push_proto::v1::{Attachment, AttachmentKind};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{FAKE_THUMBNAIL, Upload};

/// What the fake server answers with for the upload `id`: a 1×1 image with its thumbnail, or
/// a file with its name.
pub(super) fn attachment(id: Uuid, upload: &Upload) -> Attachment {
    let kind = if upload.file_name.is_some() {
        AttachmentKind::File
    } else {
        AttachmentKind::Image
    };
    let image = kind == AttachmentKind::Image;
    Attachment {
        attachment_id: id_bytes(id),
        media_type: upload.media_type.clone(),
        size: upload.bytes.len() as u64,
        width: u32::from(image),
        height: u32::from(image),
        thumbnail: if image {
            FAKE_THUMBNAIL.to_vec()
        } else {
            Vec::new()
        },
        sha256: Sha256::digest(&upload.bytes).to_vec(),
        kind: kind.into(),
        file_name: upload.file_name.clone().unwrap_or_default(),
        ..Attachment::default()
    }
}
