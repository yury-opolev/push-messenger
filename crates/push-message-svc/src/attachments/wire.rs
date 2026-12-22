//! The wire form of a stored attachment.

use push_domain::{Attachment, AttachmentKind, ScanState};
use push_proto::id_bytes;
use push_proto::v1;

use crate::blocklist::HashBlocklist;

/// An attachment as clients receive it on `Deliver`. `blocklist` is the refused digests, when
/// the service has them.
pub(crate) fn attachment(
    attachment: Attachment,
    blocklist: Option<&HashBlocklist>,
) -> v1::Attachment {
    // A preview of a file that no scan cleared, or of one the blocklist refuses, is as
    // blocked as its bytes.
    let refused = blocklist.is_some_and(|list| is_listed(list, &attachment));
    let thumbnail = if attachment.file.scan_state.downloadable() && !refused {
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

/// Whether the digest of the stored bytes or of the upload is on the blocklist.
fn is_listed(blocklist: &HashBlocklist, attachment: &Attachment) -> bool {
    let uploaded = attachment.file.upload_sha256.as_deref();
    blocklist.contains(&attachment.sha256) || uploaded.is_some_and(|sha| blocklist.contains(sha))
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
        let wire = attachment(stored(file), None);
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
            assert_eq!(
                !attachment(image, None).thumbnail.is_empty(),
                shown,
                "{state:?}"
            );
        }
    }

    #[test]
    fn the_preview_of_a_blocklisted_image_is_never_delivered() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("blocked");
        let (stored_sha, upload_sha) = (vec![1; 32], vec![2; 32]);
        let line = |sha: &[u8]| {
            sha.iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        std::fs::write(
            &path,
            format!("{}\n{}\n", line(&stored_sha), line(&upload_sha)),
        )
        .unwrap();
        let list = HashBlocklist::load(&path).unwrap();
        let with = |sha: Vec<u8>, upload: Option<Vec<u8>>| {
            let mut image = stored(FileMeta {
                upload_sha256: upload,
                ..FileMeta::default()
            });
            image.sha256 = sha;
            image.thumbnail = b"preview".to_vec();
            attachment(image, Some(&list)).thumbnail
        };
        assert!(with(stored_sha, None).is_empty());
        assert!(with(vec![3; 32], Some(upload_sha)).is_empty());
        assert_eq!(with(vec![3; 32], Some(vec![4; 32])), b"preview");
    }

    #[test]
    fn an_image_and_an_unscanned_file_are_clean() {
        let wire = attachment(stored(FileMeta::default()), None);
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
