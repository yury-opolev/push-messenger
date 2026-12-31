//! Files in the local store (docs/attachments.md): the files of a queued message wait in
//! the outbox until its `SendAck`. A file read from disk keeps its path and size, not its
//! bytes; the delivered attachments gain a kind, a name and a scan state.

use push_domain::{ClientMsgId, ConversationId};
use rusqlite::{OptionalExtension, params};

use super::outbox::insert_send;
use super::{Store, approvals, bytes, correlation};
use crate::SdkError;
use crate::files::{FileSource, QueuedFile};
use crate::model::{Message, MessageKind};

/// `outbox_attachments.kind` is 0 for an image and 1 for a file; a file has its name, and
/// either its bytes or its path, and the resumable upload session kept for it. `message_attachments` gains what a delivered file carries.
pub(super) const SCHEMA_V8: &str = "
ALTER TABLE outbox_attachments ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
ALTER TABLE outbox_attachments ADD COLUMN file_name TEXT;
ALTER TABLE outbox_attachments ADD COLUMN file_path TEXT;
ALTER TABLE outbox_attachments ADD COLUMN size INTEGER NOT NULL DEFAULT 0;
ALTER TABLE outbox_attachments ADD COLUMN upload_session TEXT;
ALTER TABLE outbox_attachments ADD COLUMN upload_chunk INTEGER;
ALTER TABLE message_attachments ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
ALTER TABLE message_attachments ADD COLUMN file_name TEXT NOT NULL DEFAULT '';
ALTER TABLE message_attachments ADD COLUMN scan_state INTEGER NOT NULL DEFAULT 0;
";

impl Store {
    /// Queues a text message carrying `files` (`caption` may be empty) and stores its local
    /// echo, in one transaction. The files wait in the outbox to be uploaded.
    pub fn queue_files(
        &mut self,
        id: ConversationId,
        client_msg_id: ClientMsgId,
        caption: &str,
        files: &[QueuedFile],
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
        for (ordinal, file) in files.iter().enumerate() {
            let (held, path) = match &file.source {
                FileSource::Bytes(held) => (held.as_slice(), None),
                FileSource::Path(path) => (&[][..], Some(path.to_string_lossy().into_owned())),
            };
            tx.execute(
                "INSERT INTO outbox_attachments (client_msg_id, ordinal, media_type, bytes, kind,
                     file_name, file_path, size)
                 VALUES (?1, ?2, 'application/octet-stream', ?3, 1, ?4, ?5, ?6)",
                params![
                    bytes(client_msg_id.0),
                    i64::try_from(ordinal).unwrap_or(i64::MAX),
                    held,
                    file.name,
                    path,
                    i64::try_from(file.size).unwrap_or(i64::MAX),
                ],
            )?;
        }
        tx.commit()?;
        Ok(self.message(id, client_msg_id)?.expect("just queued"))
    }

    /// File `ordinal` of a queued message.
    pub fn outbox_file(
        &self,
        client_msg_id: ClientMsgId,
        ordinal: u32,
    ) -> Result<Option<QueuedFile>, SdkError> {
        Ok(self
            .conn
            .query_row(
                "SELECT file_name, file_path, bytes, size, upload_session, upload_chunk FROM outbox_attachments
                 WHERE client_msg_id = ?1 AND ordinal = ?2 AND kind = 1",
                params![bytes(client_msg_id.0), ordinal],
                |row| {
                    let path: Option<String> = row.get(1)?;
                    let size: i64 = row.get(3)?;
                    let session: Option<String> = row.get(4)?;
                    let chunk: Option<i64> = row.get(5)?;
                    let chunk = chunk.and_then(|chunk| u64::try_from(chunk).ok());
                    Ok(QueuedFile {
                        name: row.get(0)?,
                        source: match path {
                            Some(path) => FileSource::Path(path.into()),
                            None => FileSource::Bytes(row.get(2)?),
                        },
                        size: u64::try_from(size).unwrap_or(0),
                        session: session.zip(chunk),
                    })
                },
            )
            .optional()?)
    }

    /// The resumable upload sessions kept for a queued message's files: id and chunk size.
    pub fn upload_sessions(
        &self,
        client_msg_id: ClientMsgId,
    ) -> Result<Vec<(String, u64)>, SdkError> {
        let mut statement = self.conn.prepare_cached(
            "SELECT upload_session, upload_chunk FROM outbox_attachments
             WHERE client_msg_id = ?1 AND upload_session IS NOT NULL AND upload_chunk IS NOT NULL",
        )?;
        let rows = statement.query_map(params![bytes(client_msg_id.0)], |row| {
            let chunk: i64 = row.get(1)?;
            Ok((row.get(0)?, u64::try_from(chunk).unwrap_or(0)))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Keeps the resumable upload session of file `ordinal` of a queued message, or
    /// forgets it with `None`.
    pub fn set_upload_session(
        &mut self,
        client_msg_id: ClientMsgId,
        ordinal: u32,
        session: Option<(&str, u64)>,
    ) -> Result<(), SdkError> {
        let (id, chunk) = session.unzip();
        self.conn.execute(
            "UPDATE outbox_attachments SET upload_session = ?3, upload_chunk = ?4
             WHERE client_msg_id = ?1 AND ordinal = ?2",
            params![
                bytes(client_msg_id.0),
                ordinal,
                id,
                chunk.map(|chunk| i64::try_from(chunk).unwrap_or(i64::MAX))
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::super::tests::fixture;
    use super::super::{SCHEMA_STEPS, migrate};
    use super::*;

    fn queued(name: &str, source: FileSource, size: u64) -> QueuedFile {
        QueuedFile {
            name: name.to_owned(),
            source,
            size,
            session: None,
        }
    }

    #[test]
    fn a_database_from_before_files_gains_the_file_columns_and_keeps_its_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &SCHEMA_STEPS[..7]).unwrap();
        conn.execute_batch(
            "INSERT INTO outbox_attachments (client_msg_id, ordinal, media_type, bytes)
                 VALUES (x'01', 0, 'image/png', x'0203');
             INSERT INTO message_attachments (message_id, ordinal, attachment_id, media_type,
                 size, width, height, thumbnail, sha256)
                 VALUES (x'04', 0, x'05', 'image/png', 9, 1, 1, x'06', x'07');",
        )
        .unwrap();
        migrate(&mut conn, SCHEMA_STEPS).unwrap();
        let outbox: (i64, Option<String>, Option<String>, i64) = conn
            .query_row(
                "SELECT kind, file_name, file_path, size FROM outbox_attachments",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(outbox, (0, None, None, 0), "an old row is an image");
        let message: (i64, String, i64) = conn
            .query_row(
                "SELECT kind, file_name, scan_state FROM message_attachments",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(message, (0, String::new(), 0));
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, i64::try_from(SCHEMA_STEPS.len()).unwrap());
    }

    #[test]
    fn queued_files_keep_their_bytes_or_their_path_and_are_images_to_no_one() {
        let mut f = fixture();
        let id = ClientMsgId::new();
        let files = [
            queued("in-memory.bin", FileSource::Bytes(vec![1, 2, 3]), 3),
            queued("on-disk.bin", FileSource::Path("some/where.bin".into()), 9),
        ];
        let echo = f
            .store
            .queue_files(f.conversation, id, "two files", &files, 1_000)
            .unwrap();
        assert_eq!(echo.body.as_deref(), Some("two files"));
        let rows = f.store.outbox_images(id).unwrap();
        assert_eq!(
            rows.iter().map(|row| row.file).collect::<Vec<_>>(),
            [true, true]
        );
        for (ordinal, file) in files.iter().enumerate() {
            let held = f
                .store
                .outbox_file(id, u32::try_from(ordinal).unwrap())
                .unwrap();
            assert_eq!(held.as_ref(), Some(file));
        }
        assert_eq!(f.store.outbox_file(id, 2).unwrap(), None);
        f.store.drop_unsent(id).unwrap();
        assert_eq!(
            f.store.outbox_file(id, 0).unwrap(),
            None,
            "dropped with the message"
        );
    }

    #[test]
    fn a_resumable_session_is_kept_with_its_file_until_forgotten() {
        let mut f = fixture();
        let id = ClientMsgId::new();
        let file = queued("a.bin", FileSource::Bytes(vec![1]), 1);
        f.store
            .queue_files(f.conversation, id, "", &[file], 1_000)
            .unwrap();
        assert_eq!(f.store.outbox_file(id, 0).unwrap().unwrap().session, None);
        f.store
            .set_upload_session(id, 0, Some(("abc", 4_194_304)))
            .unwrap();
        let kept = f.store.outbox_file(id, 0).unwrap().unwrap().session;
        assert_eq!(kept, Some(("abc".to_owned(), 4_194_304)));
        f.store.set_upload_session(id, 0, None).unwrap();
        assert_eq!(f.store.outbox_file(id, 0).unwrap().unwrap().session, None);
    }
}
