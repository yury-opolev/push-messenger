//! The audit state a [`super::TestMessenger`] plays the SDK's store with: tests store a
//! notice or a status, with or without the event the SDK would send.

use std::collections::HashMap;

use push_sdk::{AuditDisclosure, AuditSelf, Conversation, ConversationId, ConversationKind, Event};

use super::TestMessenger;

/// What the SDK stored: each stored conversation's notice, and the user's own status.
#[derive(Default)]
pub(super) struct Stored {
    pub(super) conversations: HashMap<ConversationId, Option<AuditDisclosure>>,
    pub(super) status: Option<AuditSelf>,
}

impl TestMessenger {
    /// The SDK stores `audit` for `conversation`, without telling the core (a missed
    /// event).
    pub fn store_audit(&self, conversation: ConversationId, audit: Option<AuditDisclosure>) {
        self.lock().audit.conversations.insert(conversation, audit);
    }

    /// The SDK stores `audit` for `conversation`, then reports it.
    pub fn change_audit(&self, conversation: ConversationId, audit: AuditDisclosure) {
        self.store_audit(conversation, Some(audit));
        self.inject(Event::AuditChanged {
            conversation_id: conversation,
            audit,
        });
    }

    /// `conversation` as the SDK stored it: a direct chat with its stored notice.
    pub fn stored_conversation(&self, conversation: ConversationId) -> Conversation {
        let audit = self.lock().audit.conversations.get(&conversation).copied();
        Conversation {
            id: conversation,
            kind: ConversationKind::Direct,
            peer: None,
            title: None,
            last_seq: 0,
            read_seq: 0,
            unread: 0,
            peer_delivered_seq: 0,
            peer_read_seq: 0,
            updated_at: 0,
            hidden: false,
            peer_deleted: false,
            started_by_agent: false,
            audit: audit.flatten(),
        }
    }

    /// The SDK stores the user's own `status`, then reports it; `None`: audit is off.
    pub fn change_audit_status(&self, status: Option<AuditSelf>) {
        self.lock().audit.status = status;
        self.inject(Event::AuditStatusChanged(status));
    }
}
