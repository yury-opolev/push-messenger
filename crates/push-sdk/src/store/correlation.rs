//! The agent turn behind a send (docs/audit-trail.md): the ids a send carries, kept next to
//! its outbox row so a retry after a restart sends the same ids.

use push_domain::{ClientMsgId, SendCorrelation};
use push_proto::v1;
use rusqlite::{Row, Transaction, params};
use uuid::Uuid;

use super::{Store, bytes};
use crate::SdkError;

/// A side table, so a database from before correlations needs no change to its outbox. The
/// trigger drops a row's ids with the row, whether it was acknowledged, refused or dropped.
pub(super) const SCHEMA_V7: &str = "
CREATE TABLE outbox_correlation (
    client_msg_id      BLOB PRIMARY KEY,
    correlation_id     BLOB NOT NULL,
    turn_id            BLOB,
    trigger_message_id BLOB
);
CREATE TRIGGER outbox_correlation_follows_outbox AFTER DELETE ON outbox
BEGIN
    DELETE FROM outbox_correlation WHERE client_msg_id = OLD.client_msg_id;
END;
";

impl Store {
    /// The ids that the sends queued from now on carry, until changed. Sends already queued
    /// keep theirs.
    pub fn set_correlation(&mut self, correlation: Option<SendCorrelation>) {
        self.correlation = correlation;
    }
}

/// Keeps `correlation` for the send `client_msg_id`, which this transaction queued.
pub(super) fn stamp(
    tx: &Transaction<'_>,
    client_msg_id: ClientMsgId,
    correlation: Option<&SendCorrelation>,
) -> Result<(), SdkError> {
    let Some(correlation) = correlation else {
        return Ok(());
    };
    tx.execute(
        "INSERT INTO outbox_correlation (client_msg_id, correlation_id, turn_id, trigger_message_id)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            bytes(client_msg_id.0),
            bytes(correlation.correlation_id),
            correlation.turn_id.map(bytes),
            correlation.trigger_message_id.map(bytes),
        ],
    )?;
    Ok(())
}

/// A send with only the ids of correlation set, to complete a frame with.
pub(super) fn wire(correlation: Option<&SendCorrelation>) -> v1::Send {
    let Some(ids) = correlation else {
        return v1::Send::default();
    };
    v1::Send {
        correlation_id: bytes(ids.correlation_id),
        turn_id: ids.turn_id.map(bytes).unwrap_or_default(),
        trigger_message_id: ids.trigger_message_id.map(bytes).unwrap_or_default(),
        ..v1::Send::default()
    }
}

/// The ids in the columns from `first`, if the row has any.
pub(super) fn read(row: &Row<'_>, first: usize) -> rusqlite::Result<Option<SendCorrelation>> {
    let id = |index: usize| -> rusqlite::Result<Option<Uuid>> {
        let value: Option<Vec<u8>> = row.get(index)?;
        Ok(value.and_then(|value| Uuid::from_slice(&value).ok()))
    };
    let Some(correlation_id) = id(first)? else {
        return Ok(None);
    };
    Ok(Some(SendCorrelation {
        correlation_id,
        turn_id: id(first + 1)?,
        trigger_message_id: id(first + 2)?,
    }))
}

#[cfg(test)]
mod tests {
    use push_proto::v1::frame::Body;
    use rusqlite::Connection;

    use super::*;
    use crate::model::OutboxKind;
    use crate::store::tests::{Scratch, fixture};
    use crate::store::{SCHEMA_STEPS, Store, migrate};

    fn ids() -> SendCorrelation {
        SendCorrelation {
            correlation_id: Uuid::now_v7(),
            turn_id: Some(Uuid::now_v7()),
            trigger_message_id: Some(Uuid::now_v7()),
        }
    }

    fn sent_ids(store: &Store, id: ClientMsgId) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
        let Body::Send(send) = store.outbox_row(id).unwrap().unwrap().frame() else {
            panic!("a send");
        };
        let ids = (send.correlation_id, send.turn_id, send.trigger_message_id);
        (!ids.0.is_empty()).then_some(ids)
    }

    #[test]
    fn a_database_from_before_correlations_keeps_its_outbox_when_migrated() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &SCHEMA_STEPS[..6]).unwrap();
        conn.execute(
            "INSERT INTO outbox (client_msg_id, conversation_id, kind, body, enqueued_at)
             VALUES (x'01', x'02', 1, 'queued', 5)",
            [],
        )
        .unwrap();

        migrate(&mut conn, SCHEMA_STEPS).unwrap();

        let rows: i64 = conn
            .query_row("SELECT count(*) FROM outbox", [], |row| row.get(0))
            .unwrap();
        let stamped: i64 = conn
            .query_row("SELECT count(*) FROM outbox_correlation", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!((rows, stamped), (1, 0));
    }

    #[test]
    fn a_send_keeps_its_ids_across_a_restart_and_a_retry_until_it_leaves_the_outbox() {
        let scratch = Scratch::new();
        let mut store = Store::open(&scratch.database(), None).unwrap();
        let (me, peer) = (push_domain::UserId::new(), push_domain::UserId::new());
        store.bind_owner(me).unwrap();
        let conversation = push_domain::ConversationId::new();
        store.open_direct(conversation, peer).unwrap();
        let (stamped, plain) = (ClientMsgId::new(), ClientMsgId::new());
        let turn = ids();
        store.set_correlation(Some(turn.clone()));
        store.queue_send(conversation, stamped, "one", 1).unwrap();
        store.set_correlation(None);
        store.queue_send(conversation, plain, "two", 2).unwrap();
        drop(store);

        let mut store = Store::open(&scratch.database(), None).unwrap();
        let expected = (
            bytes(turn.correlation_id),
            bytes(turn.turn_id.unwrap()),
            bytes(turn.trigger_message_id.unwrap()),
        );
        assert_eq!(sent_ids(&store, stamped), Some(expected.clone()));
        assert_eq!(sent_ids(&store, plain), None);
        store.mark_in_flight(stamped).unwrap();
        store.requeue_in_flight().unwrap();
        assert_eq!(sent_ids(&store, stamped), Some(expected));
        assert!(store.drop_unsent(plain).unwrap());
        store.refused(stamped).unwrap();
        let left: i64 = store
            .conn
            .query_row("SELECT count(*) FROM outbox_correlation", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn edits_and_deletes_carry_no_ids_even_while_a_correlation_is_set() {
        let mut f = fixture();
        let original = ClientMsgId::new();
        let message = f
            .store
            .queue_send(f.conversation, original, "text", 1)
            .unwrap();
        f.store.set_correlation(Some(ids()));
        let (edit, delete) = (ClientMsgId::new(), ClientMsgId::new());
        let change = |store: &mut Store, id, kind| {
            let body = (kind == OutboxKind::Edit).then_some("new");
            store
                .queue_change(f.conversation, id, kind, &message, body, None, 2)
                .unwrap();
        };
        change(&mut f.store, edit, OutboxKind::Edit);
        change(&mut f.store, delete, OutboxKind::Delete);

        let stamped: i64 = f
            .store
            .conn
            .query_row("SELECT count(*) FROM outbox_correlation", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stamped, 0);
        let frames: Vec<_> = [edit, delete]
            .map(|id| f.store.outbox_row(id).unwrap().unwrap().frame())
            .into();
        assert!(matches!(frames[0], Body::Edit(_)) && matches!(frames[1], Body::Delete(_)));
    }
}
