//! The attachments messages carry, as the local store keeps them: metadata and thumbnails,
//! never the full bytes (docs/attachments.md).

use push_domain::{AttachmentId, ClientMsgId, ConversationId, MessageId};
use push_proto::v1::{Deliver, EntryKind};
use rusqlite::{OptionalExtension, Row, params};

use super::{Applied, Store, bytes, uuid_at};
use crate::SdkError;
use crate::attachments::AttachmentInfo;
use crate::files::{AttachmentKind, ScanState};
use crate::model::Message;

const ATTACHMENT_COLUMNS: &str = "SELECT attachment_id, media_type, size, width, height, thumbnail,
    sha256, kind, file_name, scan_state FROM message_attachments";

fn attachment_row(row: &Row<'_>) -> rusqlite::Result<AttachmentInfo> {
    let size: i64 = row.get(2)?;
    Ok(AttachmentInfo {
        id: AttachmentId(uuid_at(row, 0)?),
        media_type: row.get(1)?,
        size: u64::try_from(size).unwrap_or(0),
        width: row.get(3)?,
        height: row.get(4)?,
        thumbnail: row.get(5)?,
        sha256: row.get(6)?,
        kind: AttachmentKind::from_code(row.get(7)?),
        file_name: row.get(8)?,
        scan_state: ScanState::from_code(row.get(9)?),
    })
}

impl Store {
    /// Keeps a message entry's attachments (an edit entry's are its target's, which never
    /// change); a deleted message keeps none. Whether the message had none held before
    /// and has some now.
    pub(super) fn store_attachments(&mut self, entry: &Deliver) -> Result<bool, SdkError> {
        if entry.kind() != EntryKind::Message {
            return Ok(false);
        }
        if entry.deleted {
            self.conn.execute(
                "DELETE FROM message_attachments WHERE message_id = ?1",
                params![entry.message_id],
            )?;
            return Ok(false);
        }
        if entry.attachments.is_empty() {
            return Ok(false);
        }
        let held: i64 = self.conn.query_row(
            "SELECT count(*) FROM message_attachments WHERE message_id = ?1",
            params![entry.message_id],
            |row| row.get(0),
        )?;
        for (ordinal, attachment) in entry.attachments.iter().enumerate() {
            let Some(info) = AttachmentInfo::from_wire(attachment) else {
                tracing::warn!("skipped an attachment whose id is not an id");
                continue;
            };
            self.put_attachment(&entry.message_id, ordinal, &info)?;
        }
        Ok(held == 0)
    }

    /// Stores one attachment; a verdict already held is never taken back by a late
    /// `Pending`.
    fn put_attachment(
        &self,
        message_id: &[u8],
        ordinal: usize,
        info: &AttachmentInfo,
    ) -> Result<(), SdkError> {
        self.conn.execute(
            "INSERT INTO message_attachments (message_id, ordinal, attachment_id, media_type,
                 size, width, height, thumbnail, sha256, kind, file_name, scan_state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT (message_id, ordinal) DO UPDATE SET
                 attachment_id = excluded.attachment_id, media_type = excluded.media_type,
                 size = excluded.size, width = excluded.width, height = excluded.height,
                 thumbnail = excluded.thumbnail, sha256 = excluded.sha256,
                 kind = excluded.kind, file_name = excluded.file_name,
                 scan_state = CASE WHEN message_attachments.scan_state IN (2, 3)
                     AND excluded.scan_state = 1 THEN message_attachments.scan_state
                     ELSE excluded.scan_state END",
            params![
                message_id,
                i64::try_from(ordinal).unwrap_or(i64::MAX),
                bytes(info.id.0),
                info.media_type,
                i64::try_from(info.size).unwrap_or(i64::MAX),
                info.width,
                info.height,
                info.thumbnail,
                info.sha256,
                info.kind.code(),
                info.file_name,
                info.scan_state.code(),
            ],
        )?;
        Ok(())
    }

    /// An entry at or below the received position: a replay, unless it is the same
    /// message again with its attachments changed (the server publishes a file's scan
    /// verdict as the same entry, at the same `seq`). Then the message is `Edited`.
    pub(super) fn replayed(&mut self, entry: &Deliver) -> Result<Applied, SdkError> {
        if entry.kind() != EntryKind::Message || entry.deleted || entry.attachments.is_empty() {
            return Ok(Applied::Duplicate);
        }
        let held: Option<(Vec<u8>, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT client_msg_id, message_id FROM message
                 WHERE conversation_id = ?1 AND seq = ?2 AND deleted = 0",
                params![entry.conversation_id, entry.seq],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((client_msg_id, message_id)) = held.filter(|(_, id)| *id == entry.message_id)
        else {
            return Ok(Applied::Duplicate);
        };
        let message_id = MessageId(super::id_of(&message_id)?);
        let before = self.attachments_of(Some(message_id))?;
        self.store_attachments(entry)?;
        let after = self.attachments_of(Some(message_id))?;
        if before == after {
            return Ok(Applied::Duplicate);
        }
        let conversation = ConversationId(super::id_of(&entry.conversation_id)?);
        let client_msg_id = ClientMsgId(super::id_of(&client_msg_id)?);
        let message = self.message(conversation, client_msg_id)?;
        Ok(message.map_or(Applied::Duplicate, Applied::Edited))
    }

    /// The attachments held for a message, in order.
    pub(super) fn attachments_of(
        &self,
        message_id: Option<MessageId>,
    ) -> Result<Vec<AttachmentInfo>, SdkError> {
        let Some(message_id) = message_id else {
            return Ok(Vec::new());
        };
        let mut statement = self.conn.prepare_cached(&format!(
            "{ATTACHMENT_COLUMNS} WHERE message_id = ?1 ORDER BY ordinal"
        ))?;
        let rows = statement.query_map(params![bytes(message_id.0)], attachment_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `message` with its attachments.
    pub(super) fn with_attachments(
        &self,
        message: Option<Message>,
    ) -> Result<Option<Message>, SdkError> {
        message
            .map(|mut message| {
                message.attachments = self.attachments_of(message.message_id)?;
                Ok(message)
            })
            .transpose()
    }

    /// One attachment of a message, if held.
    pub fn attachment(
        &self,
        message_id: MessageId,
        attachment_id: AttachmentId,
    ) -> Result<Option<AttachmentInfo>, SdkError> {
        Ok(self
            .conn
            .query_row(
                &format!("{ATTACHMENT_COLUMNS} WHERE message_id = ?1 AND attachment_id = ?2"),
                params![bytes(message_id.0), bytes(attachment_id.0)],
                attachment_row,
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use push_proto::v1::{self, EntryKind};

    use super::*;
    use crate::store::tests::{attachment, entry, fixture};

    fn file(state: v1::ScanState) -> v1::Attachment {
        v1::Attachment {
            kind: v1::AttachmentKind::File.into(),
            file_name: "report.pdf".to_owned(),
            scan_state: state.into(),
            media_type: "application/pdf".to_owned(),
            width: 0,
            height: 0,
            thumbnail: Vec::new(),
            ..attachment(7)
        }
    }

    fn state_of(message: &Message) -> ScanState {
        message.attachments[0].scan_state
    }

    #[test]
    fn a_delivered_file_keeps_its_kind_name_and_scan_state() {
        let mut f = fixture();
        let mut delivered = entry(f.conversation, f.peer, 1, EntryKind::Message);
        delivered.attachments = vec![file(v1::ScanState::Pending)];
        let (Applied::Added(message), _, _) = f.store.apply_deliver(&delivered).unwrap() else {
            panic!("a new message");
        };
        let info = &message.attachments[0];
        assert_eq!(info.kind, AttachmentKind::File);
        assert_eq!(info.file_name, "report.pdf");
        assert_eq!((info.width, info.thumbnail.len()), (0, 0));
        assert_eq!(state_of(&message), ScanState::Pending);
    }

    #[test]
    fn a_same_seq_delivery_with_a_verdict_updates_the_message_it_does_not_drop_it() {
        let mut f = fixture();
        let mut first = entry(f.conversation, f.peer, 1, EntryKind::Message);
        first.attachments = vec![file(v1::ScanState::Pending)];
        f.store.apply_deliver(&first).unwrap();
        // A newer message arrives before the verdict does.
        let newer = entry(f.conversation, f.peer, 2, EntryKind::Message);
        f.store.apply_deliver(&newer).unwrap();

        let mut verdict = first.clone();
        verdict.attachments = vec![file(v1::ScanState::Clean)];
        verdict.attachments[0].attachment_id = first.attachments[0].attachment_id.clone();
        let (applied, _, _) = f.store.apply_deliver(&verdict).unwrap();
        let Applied::Edited(message) = applied else {
            panic!("the verdict is an update: {applied:?}");
        };
        assert_eq!(state_of(&message), ScanState::Clean);
        assert_eq!(message.seq, Some(1));
        assert_eq!(
            state_of(&f.store.message_at(f.conversation, 1).unwrap().unwrap()),
            ScanState::Clean
        );
    }

    #[test]
    fn a_replay_or_a_late_pending_changes_nothing() {
        let mut f = fixture();
        let mut first = entry(f.conversation, f.peer, 1, EntryKind::Message);
        first.attachments = vec![file(v1::ScanState::Pending)];
        f.store.apply_deliver(&first).unwrap();
        assert_eq!(f.store.apply_deliver(&first).unwrap().0, Applied::Duplicate);

        let mut verdict = first.clone();
        verdict.attachments[0].scan_state = v1::ScanState::Quarantined.into();
        assert!(matches!(
            f.store.apply_deliver(&verdict).unwrap().0,
            Applied::Edited(_)
        ));
        assert_eq!(
            f.store.apply_deliver(&verdict).unwrap().0,
            Applied::Duplicate
        );
        assert_eq!(
            f.store.apply_deliver(&first).unwrap().0,
            Applied::Duplicate,
            "an older Pending does not undo the verdict"
        );
        let held = f.store.message_at(f.conversation, 1).unwrap().unwrap();
        assert_eq!(state_of(&held), ScanState::Quarantined);
    }

    #[test]
    fn a_replay_of_another_entry_is_not_an_update() {
        let mut f = fixture();
        let mut first = entry(f.conversation, f.peer, 1, EntryKind::Message);
        first.attachments = vec![file(v1::ScanState::Pending)];
        f.store.apply_deliver(&first).unwrap();
        let mut other = entry(f.conversation, f.peer, 1, EntryKind::Message);
        other.attachments = vec![file(v1::ScanState::Clean)];
        assert_eq!(f.store.apply_deliver(&other).unwrap().0, Applied::Duplicate);
        let mut plain = entry(f.conversation, f.peer, 1, EntryKind::Message);
        plain.message_id = first.message_id.clone();
        assert_eq!(f.store.apply_deliver(&plain).unwrap().0, Applied::Duplicate);
        let held = f.store.message_at(f.conversation, 1).unwrap().unwrap();
        assert_eq!(state_of(&held), ScanState::Pending);
    }
}
