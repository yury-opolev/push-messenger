//! The wire form of a stored attachment.

use push_domain::{Attachment, AttachmentKind, ScanState};
use push_proto::id_bytes;
use push_proto::v1;

/// An attachment as clients receive it on `Deliver`.
pub(crate) fn attachment(attachment: Attachment) -> v1::Attachment {
    // A preview of a file that no scan cleared is as blocked as its bytes.
    let thumbnail = if attachment.file.scan_state.downloadable() {
        attachment.thumbnail
    } else {
        Vec::new()
    };
    v1::Attachment {
        attachment_id: id_bytes(attachment.id.0),
        media_type: attachment.media_type,
        size: attachment.size,
        width: attachment.width,
        height: attachment.height,
        thumbnail,
        sha256: attachment.sha256,
        kind: kind(attachment.file.kind).into(),
        file_name: attachment.file.file_name,
        scan_state: scan_state(attachment.file.scan_state).into(),
    }
}

pub(super) fn kind(kind: AttachmentKind) -> v1::AttachmentKind {
    match kind {
        AttachmentKind::Image => v1::AttachmentKind::Image,
        AttachmentKind::File => v1::AttachmentKind::File,
    }
}

/// An unscanned attachment is as downloadable as a clean one.
fn scan_state(state: ScanState) -> v1::ScanState {
    match state {
        ScanState::None | ScanState::Clean => v1::ScanState::Clean,
        ScanState::Pending => v1::ScanState::Pending,
        ScanState::Quarantined => v1::ScanState::Quarantined,
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use push_domain::{AttachmentId, FileMeta, UserId};

    use super::*;

    fn stored(file: FileMeta) -> Attachment {
        Attachment {
            id: AttachmentId::new(),
            uploader: UserId::new(),
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: "application/pdf".into(),
            size: 5,
            width: 0,
            height: 0,
            sha256: vec![1; 32],
            thumbnail: Vec::new(),
            created_at: Utc::now(),
            claimed_at: None,
            file,
        }
    }

    #[test]
    fn a_file_goes_out_with_its_kind_name_and_scan_state() {
        let file = FileMeta {
            kind: AttachmentKind::File,
            file_name: "report.pdf".into(),
            scan_state: ScanState::Pending,
            upload_sha256: None,
        };
        let wire = attachment(stored(file));
        assert_eq!(wire.kind(), v1::AttachmentKind::File);
        assert_eq!(wire.file_name, "report.pdf");
        assert_eq!(wire.scan_state(), v1::ScanState::Pending);
    }

    #[test]
    fn the_preview_waits_for_the_scan_and_stays_away_from_quarantined_files() {
        for (state, shown) in [
            (ScanState::None, true),
            (ScanState::Clean, true),
            (ScanState::Pending, false),
            (ScanState::Quarantined, false),
        ] {
            let mut image = stored(FileMeta {
                scan_state: state,
                ..FileMeta::default()
            });
            image.thumbnail = b"preview".to_vec();
            assert_eq!(!attachment(image).thumbnail.is_empty(), shown, "{state:?}");
        }
    }

    #[test]
    fn an_image_and_an_unscanned_file_are_clean() {
        let wire = attachment(stored(FileMeta::default()));
        assert_eq!(wire.kind(), v1::AttachmentKind::Image);
        assert_eq!(wire.scan_state(), v1::ScanState::Clean);
        for (state, expected) in [
            (ScanState::None, v1::ScanState::Clean),
            (ScanState::Clean, v1::ScanState::Clean),
            (ScanState::Quarantined, v1::ScanState::Quarantined),
        ] {
            assert_eq!(scan_state(state), expected);
        }
    }
}
