//! The wire form of a stored attachment.

use push_domain::Attachment;
use push_proto::id_bytes;
use push_proto::v1;

/// An attachment as clients receive it on `Deliver`.
pub(super) fn attachment(attachment: Attachment) -> v1::Attachment {
    v1::Attachment {
        attachment_id: id_bytes(attachment.id.0),
        media_type: attachment.media_type,
        size: attachment.size,
        width: attachment.width,
        height: attachment.height,
        thumbnail: attachment.thumbnail,
        sha256: attachment.sha256,
        ..Default::default()
    }
}
