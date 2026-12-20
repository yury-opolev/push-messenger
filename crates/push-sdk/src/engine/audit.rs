//! Audit disclosure on a connection (docs/audit-trail.md): the user's own status from
//! `Ready` and the flags, and each conversation's notice from `ConversationFlags`,
//! listings and `DirectOpened`.
//!
//! Listings and `DirectOpened` are snapshots, which may be older than a live notice that
//! arrived while they were asked. Each live notice gets a generation. A snapshot keeps the
//! stored notice of a conversation whose live notice came after the snapshot was asked.

use std::collections::HashMap;

use push_domain::ConversationId;
use push_proto::v1::{self, request, response};
use uuid::Uuid;

use super::{Engine, Shared};
use crate::audit::{AuditDisclosure, AuditSelf};
use crate::model::Event;

/// The order of live notices and snapshots, on one client.
#[derive(Default)]
pub(super) struct AuditOrder {
    generation: u64,
    /// The generation of each conversation's last live notice.
    live: HashMap<ConversationId, u64>,
    /// The generation when each snapshot in flight was asked, by request id.
    asked: HashMap<u64, u64>,
}

impl AuditOrder {
    pub(super) fn ask(&mut self, request_id: u64) {
        self.asked.insert(request_id, self.generation);
    }

    /// A new connection: the old one's requests are never answered.
    pub(super) fn restart(&mut self) {
        self.asked.clear();
    }

    fn answered(&mut self, request_id: u64) -> u64 {
        self.asked.remove(&request_id).unwrap_or(self.generation)
    }

    fn arrived(&mut self, conversation: ConversationId) {
        self.generation += 1;
        self.live.insert(conversation, self.generation);
    }

    /// Whether a live notice of `conversation` came after a snapshot asked at `asked`.
    fn newer(&self, conversation: ConversationId, asked: u64) -> bool {
        self.live
            .get(&conversation)
            .is_some_and(|live| *live > asked)
    }
}

impl Shared {
    /// Records the user's own audit status from `Ready`; none means audit is off.
    pub fn take_audit_status(&self, status: Option<&v1::AuditSelf>) {
        self.learn_audit_status(AuditSelf::from_wire(status));
    }

    /// Records the user's own audit status, and tells the app when it changed.
    pub fn learn_audit_status(&self, status: Option<AuditSelf>) {
        let stored = self.store().set_audit_status(status);
        match stored {
            Ok(true) => self.emit(Event::AuditStatusChanged(status)),
            Ok(false) => {}
            Err(error) => tracing::warn!(code = error.code(), "could not store the audit status"),
        }
    }

    /// A notice tells whether the user opted out: a change made on another device.
    fn learn_opt_out(&self, opted_out: bool) {
        let known = self.store().audit_status();
        if let Ok(Some(status)) = known {
            self.learn_audit_status(Some(AuditSelf {
                opted_out,
                ..status
            }));
        }
    }
}

impl Engine {
    /// One of the app's requests goes out: a snapshot is asked.
    pub fn on_request(&mut self, request_id: u64, body: &request::Body) {
        if matches!(
            body,
            request::Body::ListConversations(_) | request::Body::OpenDirect(_)
        ) {
            self.audit.ask(request_id);
        }
    }

    /// The answer to one of the app's requests, before the app reads it: a snapshot is
    /// stored here, in the order of the frames.
    pub fn on_answer(&mut self, answer: &v1::Response) {
        let request_id = answer.request_id;
        match &answer.body {
            Some(response::Body::Conversations(list)) => self.apply_listing(request_id, list),
            Some(response::Body::DirectOpened(opened)) => self.apply_opened(request_id, opened),
            _ => {}
        }
    }

    /// A conversation listing, the engine's own or the app's.
    pub(super) fn apply_listing(&mut self, request_id: u64, list: &v1::ConversationList) {
        let asked = self.audit.answered(request_id);
        for summary in &list.conversations {
            let keep = conversation_of(&summary.conversation_id)
                .is_some_and(|id| self.audit.newer(id, asked));
            let applied = self.shared.store().apply_summary(summary, keep);
            match applied {
                Ok(Some(conversation)) => {
                    self.shared.emit(Event::ConversationChanged(conversation));
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(code = error.code(), "could not store a listing"),
            }
        }
    }

    /// `DirectOpened`: the app reports the conversation once it stored the peer.
    fn apply_opened(&mut self, request_id: u64, opened: &v1::DirectOpened) {
        let asked = self.audit.answered(request_id);
        let (Some(id), Some(audit)) = (
            conversation_of(&opened.conversation_id),
            AuditDisclosure::from_wire(opened.audit.as_ref()),
        ) else {
            return;
        };
        if self.audit.newer(id, asked) {
            return;
        }
        if let Err(error) = self.shared.store().apply_audit(id, audit) {
            tracing::warn!(code = error.code(), "could not store an audit notice");
        }
    }

    /// A conversation's audit state changed, or the user joined a recorded one: the
    /// store keeps the notice, also for a conversation not listed yet, and the app is
    /// told. The notice also tells whether the user opted out.
    pub(super) fn on_audit_notice(
        &mut self,
        conversation: ConversationId,
        audit: Option<&v1::AuditDisclosure>,
    ) {
        let Some(audit) = AuditDisclosure::from_wire(audit) else {
            return;
        };
        self.audit.arrived(conversation);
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
        self.shared.learn_opt_out(audit.self_opted_out);
    }
}

fn conversation_of(id: &[u8]) -> Option<ConversationId> {
    Uuid::from_slice(id).ok().map(ConversationId)
}

#[cfg(test)]
mod tests {
    use push_proto::v1::frame::Body;
    use push_proto::v1::{request, response};

    use super::*;
    use crate::audit::AuditReason;
    use crate::engine::tests::{Fixture, fixture};
    use crate::store::bytes;

    fn flags(conversation: ConversationId, audit: Option<v1::AuditDisclosure>) -> Body {
        Body::ConversationFlags(v1::ConversationFlags {
            conversation_id: bytes(conversation.0),
            hidden: false,
            peer_deleted: false,
            audit,
        })
    }

    fn wire(recorded: bool, self_opted_out: bool) -> v1::AuditDisclosure {
        v1::AuditDisclosure {
            recorded,
            retention_days: 365,
            reason: v1::AuditReason::MemberAudited.into(),
            self_opted_out,
        }
    }

    fn recorded() -> v1::AuditDisclosure {
        wire(true, false)
    }

    fn notice(recorded: bool) -> AuditDisclosure {
        AuditDisclosure::from_wire(Some(&wire(recorded, false))).unwrap()
    }

    /// A listing of the fixture's direct conversation with `audit`.
    fn listing(f: &Fixture, audit: Option<v1::AuditDisclosure>) -> response::Body {
        response::Body::Conversations(v1::ConversationList {
            conversations: vec![v1::ConversationSummary {
                conversation_id: bytes(f.conversation.0),
                kind: v1::ConversationKind::Direct.into(),
                members: vec![bytes(f.me.0), bytes(f.peer.0)],
                audit,
                ..Default::default()
            }],
        })
    }

    fn stored(f: &Fixture, id: ConversationId) -> Option<AuditDisclosure> {
        f.shared.store().conversation(id).unwrap().unwrap().audit
    }

    fn answer(request_id: u64, body: response::Body) -> v1::Response {
        v1::Response {
            request_id,
            body: Some(body),
        }
    }

    fn list_request() -> request::Body {
        request::Body::ListConversations(v1::ListConversations::default())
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
    fn a_notice_for_a_conversation_not_stored_yet_is_kept_until_the_listing() {
        let mut f = fixture();
        let unknown = ConversationId::new();
        let (_, out) = f.frame(flags(unknown, Some(recorded())));
        assert_eq!(out.len(), 1, "a listing brings the conversation");
        let events = f.events();
        assert!(matches!(
            &events[..],
            [Event::ConversationChanged(_), Event::AuditChanged { conversation_id, .. }]
                if *conversation_id == unknown
        ));
        assert_eq!(
            stored(&f, unknown),
            Some(notice(true)),
            "kept before the listing"
        );
    }

    #[test]
    fn a_listing_asked_before_a_live_notice_does_not_undo_it() {
        let mut f = fixture();
        f.engine.on_request(7, &list_request());
        f.frame(flags(f.conversation, Some(recorded())));
        let older = listing(&f, Some(wire(false, false)));
        f.engine.on_answer(&answer(7, older));
        assert_eq!(stored(&f, f.conversation), Some(notice(true)));
    }

    #[test]
    fn a_listing_asked_after_a_live_notice_replaces_it() {
        let mut f = fixture();
        f.frame(flags(f.conversation, Some(recorded())));
        f.engine.on_request(8, &list_request());
        let newer = listing(&f, Some(wire(false, false)));
        f.engine.on_answer(&answer(8, newer));
        assert_eq!(stored(&f, f.conversation), Some(notice(false)));
        f.events();
        f.engine.on_request(9, &list_request());
        f.engine.on_answer(&answer(9, listing(&f, None)));
        assert_eq!(stored(&f, f.conversation), None, "audit was turned off");
        assert!(matches!(&f.events()[..], [Event::ConversationChanged(_)]));
    }

    #[test]
    fn the_engines_own_listing_follows_the_same_order() {
        let mut f = fixture();
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        let asked = out
            .iter()
            .find_map(|body| match body {
                Body::Request(request)
                    if matches!(request.body, Some(request::Body::ListConversations(_))) =>
                {
                    Some(request.request_id)
                }
                _ => None,
            })
            .unwrap();
        f.frame(flags(f.conversation, Some(recorded())));
        let older = listing(&f, Some(wire(false, false)));
        f.frame(Body::Response(answer(asked, older)));
        assert_eq!(stored(&f, f.conversation), Some(notice(true)));
    }

    #[test]
    fn a_direct_opened_notice_is_a_snapshot_too() {
        let mut f = fixture();
        let open = request::Body::OpenDirect(v1::OpenDirect {
            peer_user_id: bytes(f.peer.0),
        });
        let conversation_id = bytes(f.conversation.0);
        let opened = |audit| {
            response::Body::DirectOpened(v1::DirectOpened {
                conversation_id: conversation_id.clone(),
                audit: Some(audit),
            })
        };
        f.engine.on_request(3, &open);
        f.engine.on_answer(&answer(3, opened(recorded())));
        assert_eq!(stored(&f, f.conversation), Some(notice(true)));
        f.engine.on_request(4, &open);
        f.frame(flags(f.conversation, Some(wire(false, false))));
        f.engine.on_answer(&answer(4, opened(recorded())));
        assert_eq!(
            stored(&f, f.conversation),
            Some(notice(false)),
            "the live one is newer"
        );
    }

    #[test]
    fn the_status_from_ready_is_kept_until_audit_is_off_and_reported_when_it_changes() {
        let mut f = fixture();
        let status = v1::AuditSelf {
            enabled: true,
            opt_out_available: true,
            opted_out: false,
        };
        f.shared.take_audit_status(Some(&status));
        let own = AuditSelf::from_wire(Some(&status));
        assert_eq!(f.shared.store().audit_status().unwrap(), own);
        assert_eq!(f.events(), [Event::AuditStatusChanged(own)]);
        f.shared.take_audit_status(Some(&status));
        assert_eq!(f.events(), [], "the same status again");
        f.shared.take_audit_status(None);
        assert_eq!(f.shared.store().audit_status().unwrap(), None);
        assert_eq!(f.events(), [Event::AuditStatusChanged(None)]);
    }

    #[test]
    fn an_opt_out_on_another_device_reaches_the_own_status_through_the_flags() {
        let mut f = fixture();
        let status = AuditSelf {
            enabled: true,
            opt_out_available: true,
            opted_out: false,
        };
        f.shared.learn_audit_status(Some(status));
        f.events();
        f.frame(flags(f.conversation, Some(wire(true, true))));
        let opted_out = AuditSelf {
            opted_out: true,
            ..status
        };
        assert_eq!(f.shared.store().audit_status().unwrap(), Some(opted_out));
        assert!(
            f.events()
                .contains(&Event::AuditStatusChanged(Some(opted_out)))
        );
        f.frame(flags(f.conversation, Some(wire(true, true))));
        assert!(
            !f.events()
                .iter()
                .any(|event| matches!(event, Event::AuditStatusChanged(_)))
        );
    }

    #[test]
    fn flags_leave_an_unknown_own_status_alone() {
        let mut f = fixture();
        f.frame(flags(f.conversation, Some(wire(true, true))));
        assert_eq!(f.shared.store().audit_status().unwrap(), None);
        assert!(
            !f.events()
                .iter()
                .any(|event| matches!(event, Event::AuditStatusChanged(_)))
        );
    }
}
