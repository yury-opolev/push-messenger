//! Bounds on the size of answers that carry entries. A message holds up to 64 KiB of text,
//! up to four thumbnails of up to 8 KiB and up to 20 named files, so a full page of them
//! would not fit a WebSocket frame (a history page) or the gateway's gRPC decode limit (a
//! sync batch).

use prost::Message;
use prost::encoding::encoded_len_varint;
use push_proto::MAX_FRAME_BYTES;
use push_proto::v1::Deliver;

/// The most a history page's entries may take encoded: a frame, less room for the
/// `Response` and `Frame` around them.
pub(crate) const HISTORY_BUDGET: usize = MAX_FRAME_BYTES - 16 * 1024;

/// The most a sync batch's entries may take encoded: well within tonic's 4 MiB decode
/// limit.
pub(crate) const SYNC_BUDGET: usize = 2 * 1024 * 1024;

/// What one entry adds to a repeated field: its tag, its length and itself.
fn field_len(entry: &Deliver) -> usize {
    let len = entry.encoded_len();
    1 + encoded_len_varint(len as u64) + len
}

/// The newest of `entries` (oldest first) that fit in `budget`, and whether any were left
/// out. A history page is fetched backwards: leaving out the oldest keeps `before_seq`
/// paging through them next. The newest entry is kept even when it alone is over.
pub(crate) fn newest_within(entries: Vec<Deliver>, budget: usize) -> (Vec<Deliver>, bool) {
    let mut used = 0;
    let mut keep = 0;
    for entry in entries.iter().rev() {
        let len = field_len(entry);
        if keep > 0 && used + len > budget {
            break;
        }
        used += len;
        keep += 1;
    }
    let dropped = entries.len() - keep;
    (entries.into_iter().skip(dropped).collect(), dropped > 0)
}

/// The oldest of `entries` that fit in `budget`, and whether any were left out. A sync
/// batch is read from the device's positions: the rest comes in the next one. The oldest
/// entry is kept even when it alone is over.
pub(crate) fn oldest_within(mut entries: Vec<Deliver>, budget: usize) -> (Vec<Deliver>, bool) {
    let mut used = 0;
    let mut keep = 0;
    for entry in &entries {
        let len = field_len(entry);
        if keep > 0 && used + len > budget {
            break;
        }
        used += len;
        keep += 1;
    }
    let dropped = entries.len() > keep;
    entries.truncate(keep);
    (entries, dropped)
}

#[cfg(test)]
mod tests {
    use push_domain::{
        MAX_ATTACHMENTS_PER_MESSAGE, MAX_FILES_PER_MESSAGE, MAX_HISTORY_PAGE, MAX_SYNC_BATCH,
    };
    use push_media::THUMBNAIL_MAX_BYTES;
    use push_proto::internal::v1::SyncResponse;
    use push_proto::v1::{
        Attachment, AttachmentKind, HistoryPage, Response, ScanState, frame::Body, response,
    };
    use push_proto::{decode_frame, encode_frame};

    use super::*;

    /// An entry with four thumbnails of the largest size, the most files with the longest
    /// names, and a caption.
    fn heavy(seq: i64) -> Deliver {
        let attachment = Attachment {
            attachment_id: vec![7; 16],
            media_type: "image/png".to_owned(),
            size: 10 * 1024 * 1024,
            width: 4096,
            height: 4096,
            thumbnail: vec![0xAB; THUMBNAIL_MAX_BYTES],
            sha256: vec![1; 32],
            ..Default::default()
        };
        let file = Attachment {
            media_type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                .to_owned(),
            width: 0,
            height: 0,
            thumbnail: Vec::new(),
            kind: AttachmentKind::File.into(),
            file_name: "n".repeat(push_media::files::MAX_FILE_NAME_BYTES),
            scan_state: ScanState::Quarantined.into(),
            ..attachment.clone()
        };
        let mut attachments = vec![attachment; MAX_ATTACHMENTS_PER_MESSAGE];
        attachments.extend(vec![file; MAX_FILES_PER_MESSAGE]);
        Deliver {
            conversation_id: vec![3; 16],
            seq,
            message_id: vec![4; 16],
            sender_id: vec![5; 16],
            body: Some(b"a caption".to_vec()),
            attachments,
            ..Deliver::default()
        }
    }

    #[test]
    fn the_heaviest_entry_alone_fits_a_history_page() {
        let mut entry = heavy(i64::MAX);
        entry.body = Some(vec![b'x'; push_domain::MAX_TEXT_BYTES]);
        assert!(
            field_len(&entry) < HISTORY_BUDGET,
            "{} bytes",
            field_len(&entry)
        );
    }

    #[test]
    fn a_history_page_of_heavy_entries_fits_a_frame_and_keeps_the_newest() {
        let entries: Vec<Deliver> = (1..=i64::from(MAX_HISTORY_PAGE)).map(heavy).collect();

        let (kept, cut) = newest_within(entries, HISTORY_BUDGET);

        assert!(cut);
        assert_eq!(kept.last().unwrap().seq, i64::from(MAX_HISTORY_PAGE));
        let frame = encode_frame(Body::Response(Response {
            request_id: u64::MAX,
            body: Some(response::Body::History(HistoryPage {
                reaction_rev: None,
                entries: kept,
                has_more: true,
            })),
        }));
        assert!(frame.len() <= MAX_FRAME_BYTES, "{} bytes", frame.len());
        decode_frame(&frame).unwrap();
    }

    #[test]
    fn a_sync_batch_of_heavy_entries_fits_the_budget_and_keeps_the_oldest() {
        let entries: Vec<Deliver> = (1..=i64::from(MAX_SYNC_BATCH)).map(heavy).collect();

        let (kept, cut) = oldest_within(entries, SYNC_BUDGET);

        assert!(cut);
        assert_eq!(kept[0].seq, 1);
        let response = SyncResponse {
            entries: kept,
            more: true,
        };
        assert!(response.encoded_len() <= SYNC_BUDGET);
    }

    #[test]
    fn one_entry_is_kept_even_over_the_budget() {
        let (newest, cut) = newest_within(vec![heavy(1), heavy(2)], 1);
        assert_eq!((newest.len(), newest[0].seq, cut), (1, 2, true));
        let (oldest, cut) = oldest_within(vec![heavy(1), heavy(2)], 1);
        assert_eq!((oldest.len(), oldest[0].seq, cut), (1, 1, true));
    }

    #[test]
    fn entries_within_the_budget_are_all_kept() {
        let (kept, cut) = newest_within(vec![heavy(1), heavy(2)], HISTORY_BUDGET);
        assert_eq!((kept.len(), cut), (2, false));
        let (kept, cut) = oldest_within(vec![heavy(1), heavy(2)], SYNC_BUDGET);
        assert_eq!((kept.len(), cut), (2, false));
    }
}
