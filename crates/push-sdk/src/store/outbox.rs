//! The outbox (spec §8.4): sends, edits and deletes waiting for their `SendAck`, sent in
//! order per conversation, one at a time, with the same `client_msg_id` on every attempt.

use push_domain::{AttachmentId, ClientMsgId, ConversationId, MessageId, SendCorrelation, UserId};
use push_proto::v1;
use rusqlite::{OptionalExtension, Row, params};
use uuid::Uuid;

use super::{Store, bytes, id_of, uuid_at};
use super::{approvals, correlation};
use crate::SdkError;
use crate::attachments::ImageUpload;
use crate::model::{Message, MessageKind, OutboxKind, redacted};

/// A row of the outbox.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OutboxRow {
    pub client_msg_id: ClientMsgId,
    pub conversation_id: ConversationId,
    pub kind: OutboxKind,
    pub target_message_id: Option<MessageId>,
    pub target_client_msg_id: Option<ClientMsgId>,
    /// What a send carries; an edit or delete carries its target's kind.
    pub content: MessageKind,
    pub body: Option<String>,
    pub in_flight: bool,
    pub enqueued_at: i64,
    pub attempts: u32,
    pub parent_id: Option<ClientMsgId>,
    /// The agent turn behind a send, when its client named one.
    pub correlation: Option<SendCorrelation>,
    /// What the agent of a session says about its approvals with a send.
    pub approvals_off: Option<bool>,
}

impl std::fmt::Debug for OutboxRow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OutboxRow")
            .field("client_msg_id", &self.client_msg_id)
            .field("conversation_id", &self.conversation_id)
            .field("kind", &self.kind)
            .field("target_message_id", &self.target_message_id)
            .field("target_client_msg_id", &self.target_client_msg_id)
            .field("content", &self.content)
            .field("body", &redacted(&self.body))
            .field("in_flight", &self.in_flight)
            .field("enqueued_at", &self.enqueued_at)
            .field("attempts", &self.attempts)
            .field("parent_id", &self.parent_id)
            .field("correlation", &self.correlation)
            .field("approvals_off", &self.approvals_off)
            .finish()
    }
}

impl OutboxRow {
    /// The frame that sends this row, with no attachments.
    #[cfg(test)]
    pub fn frame(&self) -> v1::frame::Body {
        self.frame_with(&[])
    }

    /// The frame that sends this row; a send carries `attachments`, the uploads of its
    /// images.
    pub fn frame_with(&self, attachments: &[AttachmentId]) -> v1::frame::Body {
        let conversation_id = bytes(self.conversation_id.0);
        let client_msg_id = bytes(self.client_msg_id.0);
        match self.kind {
            OutboxKind::Send => v1::frame::Body::Send(v1::Send {
                client_msg_id,
                conversation_id,
                content_type: self.content.content_type().into(),
                body: self.body.clone().unwrap_or_default().into_bytes(),
                client_ts: Some(self.enqueued_at),
                attachments: attachments
                    .iter()
                    .map(|id| v1::AttachmentRef {
                        attachment_id: bytes(id.0),
                    })
                    .collect(),
                approvals_off: self.approvals_off,
                ..correlation::wire(self.correlation.as_ref())
            }),
            OutboxKind::Edit => v1::frame::Body::Edit(v1::Edit {
                client_msg_id,
                conversation_id,
                target: Some(match (self.target_message_id, self.target_client_msg_id) {
                    (Some(id), _) => v1::edit::Target::TargetMessageId(bytes(id.0)),
                    (None, Some(id)) => v1::edit::Target::TargetClientMsgId(bytes(id.0)),
                    (None, None) => v1::edit::Target::TargetMessageId(Vec::new()),
                }),
                body: self.body.clone().unwrap_or_default().into_bytes(),
                client_ts: Some(self.enqueued_at),
            }),
            OutboxKind::Delete => v1::frame::Body::Delete(v1::Delete {
                client_msg_id,
                conversation_id,
                target: Some(match (self.target_message_id, self.target_client_msg_id) {
                    (Some(id), _) => v1::delete::Target::TargetMessageId(bytes(id.0)),
                    (None, Some(id)) => v1::delete::Target::TargetClientMsgId(bytes(id.0)),
                    (None, None) => v1::delete::Target::TargetMessageId(Vec::new()),
                }),
            }),
        }
    }
}

impl Store {
    /// Queues a text message and stores its local echo, in one transaction.
    #[cfg(test)]
    pub fn queue_send(
        &mut self,
        id: ConversationId,
        client_msg_id: ClientMsgId,
        body: &str,
        now_us: i64,
    ) -> Result<Message, SdkError> {
        self.queue_content(id, client_msg_id, MessageKind::Text, body, None, now_us)
    }

    /// Whether anything waits for the server.
    pub fn has_unsent(&self) -> Result<bool, SdkError> {
        let any = "SELECT EXISTS (SELECT 1 FROM outbox)";
        Ok(self.conn.query_row(any, [], |row| row.get(0))?)
    }

    /// Queues a message of `kind` (an answer names its card's `seq`) and stores its local
    /// echo, in one transaction.
    pub fn queue_content(
        &mut self,
        id: ConversationId,
        client_msg_id: ClientMsgId,
        kind: MessageKind,
        body: &str,
        card_seq: Option<i64>,
        now_us: i64,
    ) -> Result<Message, SdkError> {
        let me = self.me()?;
        let tx = self.conn.transaction()?;
        insert_send(&tx, me, id, client_msg_id, kind, body, card_seq, now_us)?;
        correlation::stamp(&tx, client_msg_id, self.correlation.as_ref())?;
        approvals::stamp(&tx, (id, client_msg_id), self.approvals_off)?;
        tx.commit()?;
        Ok(self.message(id, client_msg_id)?.expect("just queued"))
    }

    /// Queues a text message carrying `images` (`caption` may be empty) and stores its
    /// local echo, in one transaction. The images wait in the outbox to be uploaded.
    pub fn queue_images(
        &mut self,
        id: ConversationId,
        client_msg_id: ClientMsgId,
        caption: &str,
        images: &[ImageUpload],
        now_us: i64,
    ) -> Result<Message, SdkError> {
        let me = self.me()?;
        let tx = self.conn.transaction()?;
        insert_send(
            &tx,
            me,
            id,
            client_msg_id,
            MessageKind::Text,
            caption,
            None,
            now_us,
        )?;
        correlation::stamp(&tx, client_msg_id, self.correlation.as_ref())?;
        approvals::stamp(&tx, (id, client_msg_id), self.approvals_off)?;
        for (ordinal, image) in images.iter().enumerate() {
            tx.execute(
                "INSERT INTO outbox_attachments (client_msg_id, ordinal, media_type, bytes)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    bytes(client_msg_id.0),
                    i64::try_from(ordinal).unwrap_or(i64::MAX),
                    image.media_type,
                    image.bytes
                ],
            )?;
        }
        tx.commit()?;
        Ok(self.message(id, client_msg_id)?.expect("just queued"))
    }

    /// The images a queued message carries, in order, with their uploads.
    pub fn outbox_images(&self, client_msg_id: ClientMsgId) -> Result<Vec<PendingImage>, SdkError> {
        let mut statement = self.conn.prepare_cached(
            "SELECT ordinal, upload_id, upload_expires_at, kind FROM outbox_attachments
             WHERE client_msg_id = ?1 ORDER BY ordinal",
        )?;
        let rows = statement.query_map(params![bytes(client_msg_id.0)], |row| {
            let upload: Option<Vec<u8>> = row.get(1)?;
            let expires_at: Option<i64> = row.get(2)?;
            let upload = upload
                .and_then(|id| Uuid::from_slice(&id).ok())
                .zip(expires_at)
                .map(|(id, expires_at)| (AttachmentId(id), expires_at));
            Ok(PendingImage {
                ordinal: row.get(0)?,
                upload,
                file: row.get::<_, i64>(3)? == 1,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The media type and bytes of a queued message's image.
    pub fn outbox_image_bytes(
        &self,
        client_msg_id: ClientMsgId,
        ordinal: u32,
    ) -> Result<Option<(String, Vec<u8>)>, SdkError> {
        Ok(self
            .conn
            .query_row(
                "SELECT media_type, bytes FROM outbox_attachments
                 WHERE client_msg_id = ?1 AND ordinal = ?2",
                params![bytes(client_msg_id.0), ordinal],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Records the upload of a queued message's image; `expires_at` in microseconds.
    pub fn set_upload(
        &mut self,
        client_msg_id: ClientMsgId,
        ordinal: u32,
        upload: AttachmentId,
        expires_at: i64,
    ) -> Result<(), SdkError> {
        self.conn.execute(
            "UPDATE outbox_attachments SET upload_id = ?3, upload_expires_at = ?4
             WHERE client_msg_id = ?1 AND ordinal = ?2",
            params![bytes(client_msg_id.0), ordinal, bytes(upload.0), expires_at],
        )?;
        Ok(())
    }

    /// Forgets the uploads of a queued message's images (expired or refused): they are
    /// uploaded again.
    pub fn clear_uploads(&mut self, client_msg_id: ClientMsgId) -> Result<(), SdkError> {
        self.conn.execute(
            "UPDATE outbox_attachments SET upload_id = NULL, upload_expires_at = NULL
             WHERE client_msg_id = ?1",
            params![bytes(client_msg_id.0)],
        )?;
        Ok(())
    }

    /// A queued message's images are uploading: it is not due until they are done.
    pub fn mark_uploading(&mut self, client_msg_id: ClientMsgId) -> Result<(), SdkError> {
        self.conn.execute(
            "UPDATE outbox SET state = 2 WHERE client_msg_id = ?1",
            params![bytes(client_msg_id.0)],
        )?;
        Ok(())
    }

    /// Whether an answer of the user's to the card at `card_seq` still waits in the outbox.
    pub fn has_unsent_answer(&self, id: ConversationId, card_seq: i64) -> Result<bool, SdkError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM outbox o JOIN message m
                 ON m.conversation_id = o.conversation_id AND m.client_msg_id = o.client_msg_id
             WHERE o.conversation_id = ?1 AND o.kind = 1 AND m.content_type = ?2
                 AND m.card_seq = ?3)",
            params![bytes(id.0), MessageKind::Answer.code(), card_seq],
            |row| row.get(0),
        )?)
    }

    /// Queues an edit or a delete of `target`, after `parent` when the target is still in
    /// the outbox.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_change(
        &mut self,
        id: ConversationId,
        client_msg_id: ClientMsgId,
        kind: OutboxKind,
        target: &Message,
        body: Option<&str>,
        parent: Option<ClientMsgId>,
        now_us: i64,
    ) -> Result<(), SdkError> {
        self.conn.execute(
            "INSERT INTO outbox (client_msg_id, conversation_id, kind, target_message_id,
                 target_client_msg_id, content_type, body, enqueued_at, parent_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?9, ?6, ?7, ?8)",
            params![
                bytes(client_msg_id.0),
                bytes(id.0),
                kind.code(),
                target.message_id.map(|id| bytes(id.0)),
                bytes(target.client_msg_id.0),
                body.map(str::as_bytes),
                now_us,
                parent.map(|id| bytes(id.0)),
                target.kind.code(),
            ],
        )?;
        Ok(())
    }

    pub fn outbox_row(&self, client_msg_id: ClientMsgId) -> Result<Option<OutboxRow>, SdkError> {
        Ok(self
            .conn
            .query_row(
                &format!("{OUTBOX_COLUMNS} WHERE outbox.client_msg_id = ?1"),
                params![bytes(client_msg_id.0)],
                outbox_row,
            )
            .optional()?)
    }

    /// Every row, in sending order.
    pub fn outbox(&self) -> Result<Vec<OutboxRow>, SdkError> {
        let mut statement = self
            .conn
            .prepare(&format!("{OUTBOX_COLUMNS} ORDER BY outbox.rowid"))?;
        let rows = statement.query_map([], outbox_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// An unsent queued message gets a new body in place (spec §8.4); false if it was
    /// sent at least once already.
    pub fn edit_unsent(
        &mut self,
        client_msg_id: ClientMsgId,
        body: &str,
    ) -> Result<bool, SdkError> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE outbox SET body = ?2
             WHERE client_msg_id = ?1 AND kind = 1 AND attempts = 0 AND state IN (0, 2)",
            params![bytes(client_msg_id.0), body.as_bytes()],
        )?;
        if changed > 0 {
            tx.execute(
                "UPDATE message SET body = ?2 WHERE client_msg_id = ?1 AND seq IS NULL",
                params![bytes(client_msg_id.0), body.as_bytes()],
            )?;
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// An unsent queued message is dropped with its local echo and its images (spec §8.4:
    /// cancel, or a delete before sending), even while they upload; false if it was sent
    /// at least once already.
    pub fn drop_unsent(&mut self, client_msg_id: ClientMsgId) -> Result<bool, SdkError> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "DELETE FROM outbox WHERE client_msg_id = ?1 AND attempts = 0 AND state IN (0, 2)",
            params![bytes(client_msg_id.0)],
        )?;
        if changed > 0 {
            tx.execute(
                "DELETE FROM message WHERE client_msg_id = ?1 AND seq IS NULL",
                params![bytes(client_msg_id.0)],
            )?;
            tx.execute(
                "DELETE FROM outbox_attachments WHERE client_msg_id = ?1",
                params![bytes(client_msg_id.0)],
            )?;
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// The rows to send now: per conversation the first row, if it is queued and due.
    pub fn due(&self, now_ms: i64) -> Result<Vec<OutboxRow>, SdkError> {
        let mut statement = self.conn.prepare(&format!(
            "{OUTBOX_COLUMNS} WHERE outbox.rowid IN (SELECT MIN(rowid) FROM outbox GROUP BY conversation_id)
                 AND outbox.state = 0 AND outbox.next_attempt_at <= ?1 ORDER BY outbox.rowid"
        ))?;
        let rows = statement.query_map(params![now_ms], outbox_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// When the next row waiting for a retry is due, in milliseconds since the epoch.
    pub fn next_due(&self) -> Result<Option<i64>, SdkError> {
        Ok(self.conn.query_row(
            "SELECT MIN(next_attempt_at) FROM outbox
             WHERE rowid IN (SELECT MIN(rowid) FROM outbox GROUP BY conversation_id) AND state = 0",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn mark_in_flight(&mut self, client_msg_id: ClientMsgId) -> Result<(), SdkError> {
        self.conn.execute(
            "UPDATE outbox SET state = 1, attempts = attempts + 1 WHERE client_msg_id = ?1",
            params![bytes(client_msg_id.0)],
        )?;
        Ok(())
    }

    /// The connection dropped: rows in flight are queued again, to be sent again with the
    /// same `client_msg_id`, and so are rows whose images were uploading (the uploads
    /// that finished are kept).
    pub fn requeue_in_flight(&mut self) -> Result<(), SdkError> {
        self.conn
            .execute("UPDATE outbox SET state = 0 WHERE state IN (1, 2)", [])?;
        Ok(())
    }

    pub fn retry_at(&mut self, client_msg_id: ClientMsgId, at_ms: i64) -> Result<(), SdkError> {
        self.conn.execute(
            "UPDATE outbox SET state = 0, next_attempt_at = ?2 WHERE client_msg_id = ?1",
            params![bytes(client_msg_id.0), at_ms],
        )?;
        Ok(())
    }

    /// The server stored the row: it leaves the outbox with its images, and a message's
    /// local echo gets its server id and position. The row, if it was still there.
    pub fn acknowledged(&mut self, ack: &v1::SendAck) -> Result<Option<OutboxRow>, SdkError> {
        let client_msg_id = ClientMsgId(id_of(&ack.client_msg_id)?);
        let Some(row) = self.outbox_row(client_msg_id)? else {
            return Ok(None);
        };
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM outbox WHERE client_msg_id = ?1",
            params![bytes(client_msg_id.0)],
        )?;
        tx.execute(
            "DELETE FROM outbox_attachments WHERE client_msg_id = ?1",
            params![bytes(client_msg_id.0)],
        )?;
        if row.kind == OutboxKind::Send {
            tx.execute(
                "UPDATE message SET seq = COALESCE(seq, ?3), message_id = ?4, server_ts = ?5
                 WHERE conversation_id = ?1 AND client_msg_id = ?2",
                params![
                    bytes(row.conversation_id.0),
                    bytes(client_msg_id.0),
                    ack.seq,
                    ack.message_id,
                    ack.server_ts
                ],
            )?;
            tx.execute(
                "UPDATE conversation SET last_seq = MAX(last_seq, ?2), updated_at = MAX(updated_at, ?3)
                 WHERE id = ?1",
                params![bytes(row.conversation_id.0), ack.seq, ack.server_ts],
            )?;
        }
        tx.commit()?;
        Ok(Some(row))
    }

    /// The server refused the row for good: it leaves the outbox with a message's local
    /// echo, and so do the rows that change the refused message. Every row removed.
    pub fn refused(&mut self, client_msg_id: ClientMsgId) -> Result<Vec<OutboxRow>, SdkError> {
        let Some(row) = self.outbox_row(client_msg_id)? else {
            return Ok(Vec::new());
        };
        let mut removed = vec![row.clone()];
        if row.kind == OutboxKind::Send {
            removed.extend(self.outbox()?.into_iter().filter(|other| {
                other.target_client_msg_id == Some(client_msg_id)
                    && other.client_msg_id != client_msg_id
            }));
        }
        let tx = self.conn.transaction()?;
        for gone in &removed {
            tx.execute(
                "DELETE FROM outbox WHERE client_msg_id = ?1",
                params![bytes(gone.client_msg_id.0)],
            )?;
            tx.execute(
                "DELETE FROM outbox_attachments WHERE client_msg_id = ?1",
                params![bytes(gone.client_msg_id.0)],
            )?;
        }
        if row.kind == OutboxKind::Send {
            tx.execute(
                "DELETE FROM message WHERE conversation_id = ?1 AND client_msg_id = ?2 AND seq IS NULL",
                params![bytes(row.conversation_id.0), bytes(client_msg_id.0)],
            )?;
        }
        tx.commit()?;
        Ok(removed)
    }
}

/// The columns of a row, with the ids of its agent turn: the side table joins in `c`.
const OUTBOX_COLUMNS: &str = "SELECT outbox.client_msg_id, outbox.conversation_id, outbox.kind,
    outbox.target_message_id, outbox.target_client_msg_id, outbox.body, outbox.state,
    outbox.enqueued_at, outbox.attempts, outbox.parent_id, outbox.content_type,
    c.correlation_id, c.turn_id, c.trigger_message_id, (SELECT m.approvals_off FROM message m
        WHERE m.conversation_id = outbox.conversation_id AND m.client_msg_id = outbox.client_msg_id)
    FROM outbox LEFT JOIN outbox_correlation c ON c.client_msg_id = outbox.client_msg_id";

/// An image of a queued message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingImage {
    pub ordinal: u32,
    /// Its upload and when that expires (microseconds, server clock), once uploaded.
    pub upload: Option<(AttachmentId, i64)>,
    /// A file rather than an image.
    pub file: bool,
}

/// The outbox row of a message and its local echo.
#[allow(clippy::too_many_arguments)]
pub(super) fn insert_send(
    tx: &rusqlite::Transaction<'_>,
    me: UserId,
    id: ConversationId,
    client_msg_id: ClientMsgId,
    kind: MessageKind,
    body: &str,
    card_seq: Option<i64>,
    now_us: i64,
) -> Result<(), SdkError> {
    tx.execute(
        "INSERT INTO outbox (client_msg_id, conversation_id, kind, content_type, body, enqueued_at)
         VALUES (?1, ?2, 1, ?3, ?4, ?5)",
        params![
            bytes(client_msg_id.0),
            bytes(id.0),
            kind.code(),
            body.as_bytes(),
            now_us
        ],
    )?;
    tx.execute(
        "INSERT INTO message (conversation_id, client_msg_id, sender_id, content_type, body,
             client_ts, card_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            bytes(id.0),
            bytes(client_msg_id.0),
            bytes(me.0),
            kind.code(),
            body.as_bytes(),
            now_us,
            card_seq
        ],
    )?;
    Ok(())
}

fn outbox_row(row: &Row<'_>) -> rusqlite::Result<OutboxRow> {
    let optional_id = |index: usize| -> rusqlite::Result<Option<Uuid>> {
        let value: Option<Vec<u8>> = row.get(index)?;
        Ok(value.and_then(|value| Uuid::from_slice(&value).ok()))
    };
    let body: Option<Vec<u8>> = row.get(5)?;
    let state: i64 = row.get(6)?;
    let attempts: i64 = row.get(8)?;
    Ok(OutboxRow {
        client_msg_id: ClientMsgId(uuid_at(row, 0)?),
        conversation_id: ConversationId(uuid_at(row, 1)?),
        kind: OutboxKind::from_code(row.get(2)?),
        target_message_id: optional_id(3)?.map(MessageId),
        target_client_msg_id: optional_id(4)?.map(ClientMsgId),
        content: MessageKind::from_code(row.get::<_, Option<i64>>(10)?.unwrap_or(1)),
        body: body.map(|body| String::from_utf8_lossy(&body).into_owned()),
        in_flight: state == 1,
        enqueued_at: row.get(7)?,
        attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
        parent_id: optional_id(9)?.map(ClientMsgId),
        correlation: correlation::read(row, 11)?,
        approvals_off: row.get(14)?,
    })
}

#[cfg(test)]
mod tests {
    use push_domain::{AttachmentId, UserId};
    use push_proto::v1::EntryKind;

    use super::*;
    use crate::attachments::ImageUpload;
    use crate::model::MessageStatus;
    use crate::store::Applied;
    use crate::store::tests::{Fixture, entry, fixture};

    #[test]
    fn the_outbox_sends_one_row_per_conversation_in_order() {
        let mut f = fixture();
        let other = ConversationId::new();
        f.store.open_direct(other, UserId::new()).unwrap();
        let (a, b, c) = (ClientMsgId::new(), ClientMsgId::new(), ClientMsgId::new());
        f.store.queue_send(f.conversation, a, "a", 1).unwrap();
        f.store.queue_send(f.conversation, b, "b", 2).unwrap();
        f.store.queue_send(other, c, "c", 3).unwrap();
        let due: Vec<_> = f
            .store
            .due(0)
            .unwrap()
            .iter()
            .map(|row| row.client_msg_id)
            .collect();
        assert_eq!(due, [a, c]);
        f.store.mark_in_flight(a).unwrap();
        let due: Vec<_> = f
            .store
            .due(0)
            .unwrap()
            .iter()
            .map(|row| row.client_msg_id)
            .collect();
        assert_eq!(due, [c], "b waits for a");
        // A dropped connection queues a again, to be sent with the same id.
        f.store.requeue_in_flight().unwrap();
        let row = f.store.outbox_row(a).unwrap().unwrap();
        assert_eq!((row.in_flight, row.attempts), (false, 1));
        // A retry later holds the conversation back until it is due.
        f.store.retry_at(a, 5_000).unwrap();
        let due: Vec<_> = f
            .store
            .due(4_999)
            .unwrap()
            .iter()
            .map(|row| row.client_msg_id)
            .collect();
        assert_eq!(due, [c]);
        assert_eq!(f.store.next_due().unwrap(), Some(0));
        assert_eq!(f.store.due(5_000).unwrap()[0].client_msg_id, a);
    }

    #[test]
    fn an_unsent_message_is_edited_in_place_or_dropped_but_a_sent_one_is_not() {
        let mut f = fixture();
        let (a, b) = (ClientMsgId::new(), ClientMsgId::new());
        f.store.queue_send(f.conversation, a, "first", 1).unwrap();
        f.store.queue_send(f.conversation, b, "second", 2).unwrap();
        assert!(f.store.edit_unsent(a, "first, fixed").unwrap());
        assert_eq!(
            f.store
                .message(f.conversation, a)
                .unwrap()
                .unwrap()
                .body
                .as_deref(),
            Some("first, fixed")
        );
        let row = f.store.outbox_row(a).unwrap().unwrap();
        assert!(!format!("{row:?}").contains("fixed"), "Debug shows no body");
        assert!(f.store.drop_unsent(b).unwrap());
        assert!(f.store.message(f.conversation, b).unwrap().is_none());
        f.store.mark_in_flight(a).unwrap();
        assert!(!f.store.edit_unsent(a, "too late").unwrap());
        assert!(!f.store.drop_unsent(a).unwrap());
    }

    #[test]
    fn a_refused_message_takes_its_changes_and_its_echo_along() {
        let mut f = fixture();
        let original = ClientMsgId::new();
        let message = f
            .store
            .queue_send(f.conversation, original, "hi", 1)
            .unwrap();
        f.store.mark_in_flight(original).unwrap();
        let edit = ClientMsgId::new();
        f.store
            .queue_change(
                f.conversation,
                edit,
                OutboxKind::Edit,
                &message,
                Some("hi!"),
                Some(original),
                2,
            )
            .unwrap();
        let removed: Vec<_> = f
            .store
            .refused(original)
            .unwrap()
            .iter()
            .map(|row| row.client_msg_id)
            .collect();
        assert_eq!(removed, [original, edit]);
        assert!(f.store.outbox().unwrap().is_empty());
        assert!(f.store.message(f.conversation, original).unwrap().is_none());
    }

    #[test]
    fn receipts_keep_the_highest_positions_and_drive_the_status() {
        let mut f = fixture();
        let client_msg_id = ClientMsgId::new();
        let queued = f
            .store
            .queue_send(f.conversation, client_msg_id, "hi", 10)
            .unwrap();
        assert_eq!(queued.status, MessageStatus::Pending);
        let ack = v1::SendAck {
            client_msg_id: bytes(client_msg_id.0),
            message_id: bytes(Uuid::now_v7()),
            seq: 1,
            server_ts: 20,
        };
        assert!(f.store.acknowledged(&ack).unwrap().is_some());
        assert!(f.store.acknowledged(&ack).unwrap().is_none());
        let status = |f: &Fixture| {
            f.store
                .message(f.conversation, client_msg_id)
                .unwrap()
                .unwrap()
                .status
        };
        assert_eq!(status(&f), MessageStatus::Sent);
        assert!(
            f.store
                .apply_receipt(f.conversation, 1, 0)
                .unwrap()
                .is_some()
        );
        assert_eq!(status(&f), MessageStatus::Delivered);
        assert!(
            f.store
                .apply_receipt(f.conversation, 1, 1)
                .unwrap()
                .is_some()
        );
        assert_eq!(status(&f), MessageStatus::Read);
        // A late, lower receipt moves nothing.
        assert!(
            f.store
                .apply_receipt(f.conversation, 0, 0)
                .unwrap()
                .is_none()
        );
        assert_eq!(status(&f), MessageStatus::Read);
        assert_eq!(
            f.store
                .message(f.conversation, client_msg_id)
                .unwrap()
                .unwrap()
                .sender_id,
            f.me
        );
    }

    #[test]
    fn the_own_message_delivered_back_is_confirmed_not_added() {
        let mut f = fixture();
        let client_msg_id = ClientMsgId::new();
        f.store
            .queue_send(f.conversation, client_msg_id, "mine", 1)
            .unwrap();
        let mut echo = entry(f.conversation, f.me, 1, EntryKind::Message);
        echo.client_msg_id = bytes(client_msg_id.0);
        let (applied, conversation, _) = f.store.apply_deliver(&echo).unwrap();
        assert!(matches!(applied, Applied::Confirmed(ref message) if message.seq == Some(1)));
        assert_eq!(
            conversation.unwrap().unread,
            0,
            "the user's own message is not unread"
        );
    }

    fn image(marker: u8) -> ImageUpload {
        ImageUpload {
            bytes: vec![marker; 100],
            media_type: "image/webp".to_owned(),
        }
    }

    #[test]
    fn queued_images_keep_their_uploads_and_leave_with_the_ack() {
        let mut f = fixture();
        let id = ClientMsgId::new();
        let queued = f
            .store
            .queue_images(f.conversation, id, "caption", &[image(1), image(2)], 10)
            .unwrap();
        assert_eq!(queued.body.as_deref(), Some("caption"));
        let pending = f.store.outbox_images(id).unwrap();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|image| image.upload.is_none()));
        assert_eq!(
            f.store.outbox_image_bytes(id, 1).unwrap(),
            Some(("image/webp".to_owned(), vec![2; 100]))
        );

        let upload = AttachmentId(Uuid::now_v7());
        f.store.set_upload(id, 0, upload, 5_000).unwrap();
        let pending = f.store.outbox_images(id).unwrap();
        assert_eq!(pending[0].upload, Some((upload, 5_000)));
        assert_eq!(pending[1].upload, None);
        f.store.clear_uploads(id).unwrap();
        assert!(
            f.store
                .outbox_images(id)
                .unwrap()
                .iter()
                .all(|image| image.upload.is_none())
        );

        // Uploading, the message can still be taken back; a dropped connection queues it
        // again.
        f.store.mark_uploading(id).unwrap();
        assert!(f.store.due(0).unwrap().is_empty());
        f.store.requeue_in_flight().unwrap();
        assert_eq!(f.store.due(0).unwrap()[0].client_msg_id, id);

        let ack = v1::SendAck {
            client_msg_id: bytes(id.0),
            message_id: bytes(Uuid::now_v7()),
            seq: 1,
            server_ts: 20,
        };
        f.store.acknowledged(&ack).unwrap();
        assert!(f.store.outbox_images(id).unwrap().is_empty());
        assert_eq!(f.store.outbox_image_bytes(id, 0).unwrap(), None);

        let other = ClientMsgId::new();
        f.store
            .queue_images(f.conversation, other, "", &[image(3)], 30)
            .unwrap();
        f.store.mark_uploading(other).unwrap();
        assert!(f.store.drop_unsent(other).unwrap());
        assert!(f.store.outbox_images(other).unwrap().is_empty());
    }

    #[test]
    fn another_user_gets_an_empty_database() {
        let mut f = fixture();
        f.store
            .queue_send(f.conversation, ClientMsgId::new(), "hi", 1)
            .unwrap();
        assert!(!f.store.bind_owner(f.me).unwrap());
        assert!(f.store.bind_owner(UserId::new()).unwrap());
        assert!(f.store.outbox().unwrap().is_empty());
        assert!(f.store.conversations().unwrap().is_empty());
    }
}
