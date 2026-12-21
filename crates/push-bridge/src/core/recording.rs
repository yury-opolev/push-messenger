//! Audit disclosure for the backend and the control channel (docs/audit-trail.md): which
//! conversations are recorded, as the messenger said last, the agent's own status, and
//! who a contact is with that flag.

use std::collections::HashMap;

use push_bridge_control::AuditInfo;
use push_sdk::{AuditDisclosure, AuditSelf, ConversationId, Event, UserId};

use super::Core;
use super::contacts::ContactChat;
use crate::backend::ContactInfo;
use crate::messenger::Messenger;

/// What the core knows about audit.
#[derive(Default)]
pub(super) struct Recording {
    /// Each conversation's notice since the bridge started.
    conversations: HashMap<ConversationId, AuditDisclosure>,
    /// The agent's own status; `None` while audit is off.
    own: Option<AuditSelf>,
}

impl<M: Messenger> Core<M> {
    /// Reads the agent's own status at the start, for the control channel.
    pub(super) fn load_audit(&mut self) {
        self.recording.own = self.messenger.audit_status();
        self.report_audit();
    }

    /// An audit event; any other event is ignored.
    pub(super) fn on_audit(&mut self, event: Event) {
        match event {
            Event::AuditChanged {
                conversation_id,
                audit,
            } => self.audit_changed(conversation_id, audit),
            Event::AuditStatusChanged(status) => self.audit_status_changed(status),
            _ => {}
        }
    }

    /// A conversation's audit state changed: its texts say so from now on.
    fn audit_changed(&mut self, conversation: ConversationId, audit: AuditDisclosure) {
        tracing::info!(event = "audit_changed", recorded = audit.recorded);
        self.recording.conversations.insert(conversation, audit);
        self.report_audit();
    }

    /// The agent's own audit status changed; `None`: audit is off.
    fn audit_status_changed(&mut self, status: Option<AuditSelf>) {
        self.recording.own = status;
        self.report_audit();
    }

    /// Whether `conversation` is recorded for audit: the latest change, else what the
    /// messenger stored.
    pub(super) fn recorded(&self, conversation: ConversationId) -> bool {
        self.notice(conversation)
            .is_some_and(|audit| audit.recorded)
    }

    fn notice(&self, conversation: ConversationId) -> Option<AuditDisclosure> {
        match self.recording.conversations.get(&conversation) {
            Some(audit) => Some(*audit),
            None => self.messenger.audit(conversation),
        }
    }

    /// The status's audit flags: absent while audit is off.
    fn report_audit(&self) {
        let own = self.recording.own.filter(|own| own.enabled);
        let notice = self
            .notice(self.conversation)
            .filter(|audit| audit.recorded);
        let audit = own.map(|own| AuditInfo {
            recorded: notice.is_some(),
            retention_days: notice.map_or(0, |audit| audit.retention_days),
            enabled: own.enabled,
            opt_out_available: own.opt_out_available,
            opted_out: own.opted_out,
        });
        self.control.update(|status| status.audit = audit);
    }

    /// Who `user` is for the backend. Their text is recorded when the chat it is posted
    /// in is: their direct chat with the agent, else the owner's.
    pub(super) async fn contact_info(&mut self, user: UserId, chat: &ContactChat) -> ContactInfo {
        let peer = self.peer(user).await;
        ContactInfo {
            handle: peer
                .as_ref()
                .map(|peer| peer.handle.clone())
                .filter(|handle| !handle.is_empty()),
            agent: peer.is_some_and(|peer| peer.agent),
            recorded: self.recorded(chat.direct().unwrap_or(self.conversation)),
        }
    }
}
