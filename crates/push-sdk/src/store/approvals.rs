//! What the agent of a session says about its approvals with a text to another agent of its owner
//! (docs/computers.md). It stands beside the text, so a retry after a restart says what was so
//! when the text was written.

use push_domain::{ClientMsgId, ConversationId};
use push_proto::v1::Deliver;
use rusqlite::{Transaction, params};

use super::{Store, bytes};
use crate::SdkError;

pub(super) const SCHEMA_V10: &str = "ALTER TABLE message ADD COLUMN approvals_off INTEGER;";

const STATE: &str = "UPDATE message SET approvals_off = ?3
    WHERE conversation_id = ?1 AND client_msg_id = ?2";

/// Keeps `approvals_off` for the text `client_msg_id`, which this transaction queued.
pub(super) fn stamp(
    tx: &Transaction<'_>,
    (id, client_msg_id): (ConversationId, ClientMsgId),
    approvals_off: Option<bool>,
) -> Result<(), SdkError> {
    if let Some(is_off) = approvals_off {
        tx.execute(STATE, params![bytes(id.0), bytes(client_msg_id.0), is_off])?;
    }
    Ok(())
}

impl Store {
    /// What the sends queued from now on say, until changed. Sends already queued keep theirs.
    pub fn state_approvals(&mut self, approvals_off: Option<bool>) {
        self.approvals_off = approvals_off;
    }

    /// Keeps what a new entry has beside its text.
    pub(super) fn store_extras(&mut self, entry: &Deliver) -> Result<(), SdkError> {
        self.store_attachments(entry)?;
        if let Some(is_off) = entry.approvals_off {
            let message = params![entry.conversation_id, entry.client_msg_id, is_off];
            self.conn.execute(STATE, message)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use push_domain::UserId;
    use push_proto::v1::EntryKind;
    use push_proto::v1::frame::Body;

    use super::*;
    use crate::store::Applied;
    use crate::store::tests::{Scratch, entry, fixture};

    fn stated_on_the_wire(store: &Store, id: ClientMsgId) -> Option<bool> {
        match store.outbox_row(id).unwrap().unwrap().frame() {
            Body::Send(send) => send.approvals_off,
            _ => panic!("a send"),
        }
    }

    #[test]
    fn a_text_says_after_a_restart_what_was_so_when_it_was_written() {
        let scratch = Scratch::new();
        let mut store = Store::open(&scratch.database(), None).unwrap();
        store.bind_owner(UserId::new()).unwrap();
        let chat = ConversationId::new();
        store.open_direct(chat, UserId::new()).unwrap();
        let ids = [ClientMsgId::new(), ClientMsgId::new(), ClientMsgId::new()];
        for (id, is_off) in [(ids[0], true), (ids[1], false)] {
            store.state_approvals(Some(is_off));
            let echo = store.queue_send(chat, id, "go", 1).unwrap();
            assert_eq!(echo.approvals_off, Some(is_off));
        }
        store.state_approvals(None);
        store.queue_send(chat, ids[2], "plain", 2).unwrap();
        drop(store);

        let store = Store::open(&scratch.database(), None).unwrap();
        let said = ids.map(|id| stated_on_the_wire(&store, id));
        assert_eq!(said, [Some(true), Some(false), None]);
    }

    #[test]
    fn a_delivered_text_keeps_what_its_sender_said() {
        let mut f = fixture();
        for (seq, stated) in [(1, Some(true)), (2, Some(false)), (3, None)] {
            let mut delivered = entry(f.conversation, f.peer, seq, EntryKind::Message);
            delivered.approvals_off = stated;
            let (applied, _, _) = f.store.apply_deliver(&delivered).unwrap();
            let Applied::Added(message) = applied else {
                panic!("not stored");
            };
            assert_eq!(message.approvals_off, stated);
        }
    }
}
