//! Audit disclosure for the backend and the control channel (docs/audit-trail.md). The
//! SDK's store is the source of truth: it keeps each conversation's notice and the
//! agent's own status in the order the server sent them. A notice event counts only for a
//! conversation that is not stored yet.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use push_bridge_control::AuditInfo;
use push_sdk::{AuditDisclosure, ConversationId, Event, UserId};

use super::Core;
use super::contacts::ContactChat;
use super::own_agents::session_texts::{Origin, title_of};
use crate::backend::ContactInfo;
use crate::messenger::Messenger;

/// What the core knows about audit beyond the SDK's store.
#[derive(Default)]
pub(super) struct Recording {
    /// The notices of conversations the SDK had not stored when they came.
    unstored: HashMap<ConversationId, AuditDisclosure>,
    /// What the backend was told last: at its start or since.
    told: AtomicBool,
}

impl<M: Messenger> Core<M> {
    /// Reports the agent's own status at the start, for the control channel.
    pub(super) fn load_audit(&mut self) {
        self.report_audit();
    }

    /// An audit event, or a change of the owner's conversation; any other event is
    /// ignored.
    pub(super) fn on_audit(&mut self, event: Event) {
        match event {
            Event::AuditChanged {
                conversation_id,
                audit,
            } => {
                tracing::info!(event = "audit_changed", recorded = audit.recorded);
                self.recording.unstored.insert(conversation_id, audit);
            }
            Event::AuditStatusChanged(None) => self.recording.unstored.clear(),
            Event::AuditStatusChanged(Some(_)) => {}
            Event::ConversationChanged(conversation) if conversation.id == self.conversation => {}
            _ => return,
        }
        self.refresh_audit();
    }

    /// Reads the audit state again: for the control channel, and for the backend when
    /// the owner's flag changed.
    pub(super) fn refresh_audit(&mut self) {
        self.report_audit();
        let recorded = self.recorded(self.conversation);
        if self.recording.told.swap(recorded, Ordering::SeqCst) != recorded {
            self.backend.set_recorded(recorded);
        }
    }

    /// The owner's flag for a backend start, which tells the backend.
    pub(super) fn start_recorded(&self) -> bool {
        let recorded = self.recorded(self.conversation);
        self.recording.told.store(recorded, Ordering::SeqCst);
        recorded
    }

    /// Whether `conversation` is recorded for audit. Audit off in the agent's own status
    /// wins over any notice: a reconnect's `Ready` says so before a listing clears them.
    pub(super) fn recorded(&self, conversation: ConversationId) -> bool {
        let on = self.messenger.audit_status().is_some_and(|own| own.enabled);
        on && self
            .notice(conversation)
            .is_some_and(|audit| audit.recorded)
    }

    /// The stored notice; a notice event's only while the conversation is not stored.
    fn notice(&self, conversation: ConversationId) -> Option<AuditDisclosure> {
        match self.messenger.audit(conversation) {
            Some(stored) => stored,
            None => self.recording.unstored.get(&conversation).copied(),
        }
    }

    /// The status's audit flags: absent while audit is off.
    fn report_audit(&self) {
        let own = self.messenger.audit_status().filter(|own| own.enabled);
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
    pub(super) async fn contact_info(
        &mut self,
        user: UserId,
        chat: &ContactChat,
        origin: Option<Origin>,
    ) -> ContactInfo {
        let peer = self.peer(user).await;
        let title = peer.as_ref().and_then(title_of);
        let is_session = origin.is_some_and(|origin| origin.is_session);
        let stated = origin.and_then(|origin| origin.approvals_off);
        ContactInfo {
            handle: peer
                .as_ref()
                .map(|peer| peer.handle.clone())
                .filter(|handle| !handle.is_empty()),
            is_own_agent: peer.as_ref().is_some_and(|peer| self.is_own_agent(peer)),
            agent: peer.is_some_and(|peer| peer.agent),
            recorded: self.recorded(chat.direct().unwrap_or(self.conversation)),
            undelivered: chat
                .direct()
                .and_then(|chat| self.contacts.sends.take_line(chat)),
            title,
            is_session,
            approvals_off: is_session && stated == Some(true),
            text: origin
                .filter(|_| self.backend.is_attached())
                .map(|origin| origin.text),
        }
    }
}
