//! Audit disclosure on a connection (docs/audit-trail.md): the user's own status from
//! `Ready`, and each conversation's notice from `ConversationFlags`.

use push_domain::ConversationId;
use push_proto::v1;

use super::{Engine, Shared};
use crate::audit::{AuditDisclosure, AuditSelf};
use crate::model::Event;

impl Shared {
    /// Records the user's own audit status from `Ready`; none means audit is off.
    pub fn take_audit_status(&self, status: Option<&v1::AuditSelf>) {
        let stored = self.store().set_audit_status(AuditSelf::from_wire(status));
        if let Err(error) = stored {
            tracing::warn!(code = error.code(), "could not store the audit status");
        }
    }
}

impl Engine {
    /// A conversation's audit state changed, or the user joined a recorded one: the
    /// store keeps the notice and the app is told. A conversation not stored yet gets
    /// its notice with the next listing.
    pub(super) fn on_audit_notice(
        &mut self,
        conversation: ConversationId,
        audit: Option<&v1::AuditDisclosure>,
    ) {
        let Some(audit) = AuditDisclosure::from_wire(audit) else {
            return;
        };
        let applied = self.shared.store().apply_audit(conversation, audit);
        match applied {
            Ok(Some(changed)) => self.shared.emit(Event::ConversationChanged(changed)),
            Ok(None) => {}
            Err(error) => tracing::warn!(code = error.code(), "could not store an audit notice"),
        }
        self.shared.emit(Event::AuditChanged {
            conversation_id: conversation,
            audit,
        });
    }
}

#[cfg(test)]
mod tests {
    use push_proto::v1::frame::Body;

    use super::*;
    use crate::audit::AuditReason;
    use crate::engine::tests::fixture;
    use crate::store::bytes;

    fn flags(conversation: ConversationId, audit: Option<v1::AuditDisclosure>) -> Body {
        Body::ConversationFlags(v1::ConversationFlags {
            conversation_id: bytes(conversation.0),
            hidden: false,
            peer_deleted: false,
            audit,
        })
    }

    fn recorded() -> v1::AuditDisclosure {
        v1::AuditDisclosure {
            recorded: true,
            retention_days: 365,
            reason: v1::AuditReason::MemberAudited.into(),
            self_opted_out: false,
        }
    }

    #[test]
    fn a_changed_audit_state_is_stored_and_reported() {
        let mut f = fixture();
        let conversation = f.conversation;
        f.frame(flags(conversation, Some(recorded())));
        let audit = AuditDisclosure {
            recorded: true,
            retention_days: 365,
            reason: AuditReason::MemberAudited,
            self_opted_out: false,
        };
        let events = f.events();
        let [
            Event::ConversationChanged(changed),
            Event::AuditChanged { .. },
        ] = &events[..]
        else {
            panic!("{events:?}");
        };
        assert_eq!(changed.audit, Some(audit));
        let reported = Event::AuditChanged {
            conversation_id: conversation,
            audit,
        };
        assert_eq!(events[1], reported);

        f.frame(flags(conversation, Some(recorded())));
        assert_eq!(f.events(), [reported], "stored already, still shown");
        f.frame(flags(conversation, None));
        assert_eq!(f.events(), [], "no audit change");
    }

    #[test]
    fn a_notice_for_a_conversation_not_stored_yet_is_reported_and_listed() {
        let mut f = fixture();
        let unknown = ConversationId::new();
        let (_, out) = f.frame(flags(unknown, Some(recorded())));
        assert_eq!(out.len(), 1, "a listing brings the conversation");
        assert!(matches!(
            &f.events()[..],
            [Event::AuditChanged { conversation_id, .. }] if *conversation_id == unknown
        ));
    }

    #[test]
    fn the_status_from_ready_is_kept_until_audit_is_off() {
        let f = fixture();
        let status = v1::AuditSelf {
            enabled: true,
            opt_out_available: true,
            opted_out: false,
        };
        f.shared.take_audit_status(Some(&status));
        let stored = f.shared.store().audit_status().unwrap();
        assert_eq!(stored, AuditSelf::from_wire(Some(&status)));
        f.shared.take_audit_status(None);
        assert_eq!(f.shared.store().audit_status().unwrap(), None);
    }
}
