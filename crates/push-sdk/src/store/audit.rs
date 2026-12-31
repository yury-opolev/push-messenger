//! The audit disclosure the store keeps (docs/audit-trail.md): each conversation's notice
//! and the user's own status.

use push_domain::ConversationId;
use push_proto::v1;
use rusqlite::{OptionalExtension, params};

use super::{Store, bytes};
use crate::SdkError;
use crate::audit::{AuditDisclosure, AuditSelf};
use crate::model::Conversation;

/// A conversation's and a contact's audit notice, packed as [`AuditDisclosure::code`];
/// NULL while the server sets none. `pending_conversation_flags` holds the live flags of a
/// conversation not stored yet, out of every listing; the trigger applies them when the
/// conversation is first stored, whatever stores it.
pub(super) const SCHEMA_V6: &str = "
ALTER TABLE conversation ADD COLUMN audit INTEGER;
ALTER TABLE contact ADD COLUMN audit INTEGER;
CREATE TABLE pending_conversation_flags (
    id           BLOB PRIMARY KEY,
    hidden       INTEGER,
    peer_deleted INTEGER,
    audit        INTEGER
);
CREATE TRIGGER conversation_takes_pending_flags AFTER INSERT ON conversation
WHEN EXISTS (SELECT 1 FROM pending_conversation_flags WHERE id = NEW.id)
BEGIN
    UPDATE conversation SET
        hidden = COALESCE((SELECT hidden FROM pending_conversation_flags WHERE id = NEW.id), hidden),
        peer_deleted = MAX(peer_deleted, COALESCE(
            (SELECT peer_deleted FROM pending_conversation_flags WHERE id = NEW.id), 0)),
        audit = COALESCE((SELECT audit FROM pending_conversation_flags WHERE id = NEW.id), audit)
    WHERE id = NEW.id;
    DELETE FROM pending_conversation_flags WHERE id = NEW.id;
END;
";

/// What live flags changed.
pub(crate) enum Flagged {
    /// The stored conversation, as it is now.
    Changed(Conversation),
    Unchanged,
    /// The conversation is not stored yet: the flags wait for it.
    Pending,
}

impl Store {
    /// A conversation's audit notice from `DirectOpened`. For a conversation not stored
    /// yet it waits until the conversation is. The conversation if it changed.
    pub fn apply_audit(
        &mut self,
        id: ConversationId,
        audit: AuditDisclosure,
    ) -> Result<Option<Conversation>, SdkError> {
        let changed = self.conn.execute(
            "UPDATE conversation SET audit = ?2 WHERE id = ?1 AND audit IS NOT ?2",
            params![bytes(id.0), audit.code()],
        )?;
        if changed > 0 {
            return self.conversation(id);
        }
        if self.conversation(id)?.is_none() {
            self.conn.execute(
                "INSERT INTO pending_conversation_flags (id, audit) VALUES (?1, ?2)
                 ON CONFLICT (id) DO UPDATE SET audit = excluded.audit",
                params![bytes(id.0), audit.code()],
            )?;
        }
        Ok(None)
    }

    /// `ConversationFlags`: hidden, the deleted peer and the audit notice, in one update.
    /// A notice left out keeps the stored one.
    pub fn apply_live_flags(
        &mut self,
        id: ConversationId,
        flags: &v1::ConversationFlags,
    ) -> Result<Flagged, SdkError> {
        let audit = AuditDisclosure::from_wire(flags.audit.as_ref()).map(AuditDisclosure::code);
        let values = params![bytes(id.0), flags.hidden, flags.peer_deleted, audit];
        let changed = self.conn.execute(
            "UPDATE conversation
             SET hidden = ?2, peer_deleted = MAX(peer_deleted, ?3), audit = COALESCE(?4, audit)
             WHERE id = ?1 AND (hidden <> ?2 OR peer_deleted < ?3
                 OR (?4 IS NOT NULL AND audit IS NOT ?4))",
            values,
        )?;
        if changed > 0 {
            return Ok(self
                .conversation(id)?
                .map_or(Flagged::Unchanged, Flagged::Changed));
        }
        if self.conversation(id)?.is_some() {
            return Ok(Flagged::Unchanged);
        }
        self.conn.execute(
            "INSERT INTO pending_conversation_flags (id, hidden, peer_deleted, audit)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET hidden = excluded.hidden,
                 peer_deleted = MAX(COALESCE(peer_deleted, 0), excluded.peer_deleted),
                 audit = COALESCE(excluded.audit, audit)",
            values,
        )?;
        Ok(Flagged::Pending)
    }

    /// A listing replaces the flags still waiting for `id`.
    pub(super) fn forget_pending_flags(&mut self, id: ConversationId) -> Result<(), SdkError> {
        self.conn.execute(
            "DELETE FROM pending_conversation_flags WHERE id = ?1",
            params![bytes(id.0)],
        )?;
        Ok(())
    }

    /// The user's own audit status from the last `Ready` or opt-out; `None` while audit
    /// is off.
    pub fn audit_status(&self) -> Result<Option<AuditSelf>, SdkError> {
        let code: Option<i64> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'audit_self'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(code.map(AuditSelf::from_code))
    }

    /// Records the user's own audit status; `None` forgets it. True if it changed.
    pub fn set_audit_status(&mut self, status: Option<AuditSelf>) -> Result<bool, SdkError> {
        if self.audit_status()? == status {
            return Ok(false);
        }
        match status {
            Some(status) => self.conn.execute(
                "INSERT INTO meta (key, value) VALUES ('audit_self', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![status.code()],
            ),
            None => self
                .conn
                .execute("DELETE FROM meta WHERE key = 'audit_self'", []),
        }?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use push_proto::v1;
    use rusqlite::Connection;

    use super::*;
    use crate::audit::AuditReason;
    use crate::model::{Contact, ContactState, ConversationKind};
    use crate::store::Flagged;
    use crate::store::tests::entry;
    use crate::store::tests::{Scratch, fixture};
    use crate::store::{SCHEMA_STEPS, migrate};

    pub(crate) fn notice(recorded: bool) -> AuditDisclosure {
        AuditDisclosure {
            recorded,
            retention_days: 730,
            reason: if recorded {
                AuditReason::MemberAudited
            } else {
                AuditReason::AllOptedOut
            },
            self_opted_out: !recorded,
        }
    }

    #[test]
    fn a_conversation_keeps_its_notice_and_a_listing_replaces_it() {
        let mut f = fixture();
        let changed = f.store.apply_audit(f.conversation, notice(true)).unwrap();
        assert_eq!(changed.unwrap().audit, Some(notice(true)));
        assert_eq!(
            f.store.apply_audit(f.conversation, notice(true)).unwrap(),
            None
        );
        let early = ConversationId::new();
        assert_eq!(f.store.apply_audit(early, notice(true)).unwrap(), None);
        assert_eq!(f.store.conversation(early).unwrap(), None, "kept apart");
        let summary = |audit: Option<v1::AuditDisclosure>| v1::ConversationSummary {
            conversation_id: bytes(f.conversation.0),
            kind: v1::ConversationKind::Direct.into(),
            members: vec![bytes(f.me.0), bytes(f.peer.0)],
            audit,
            ..Default::default()
        };
        let wire = v1::AuditDisclosure {
            recorded: false,
            retention_days: 730,
            reason: v1::AuditReason::AllOptedOut.into(),
            self_opted_out: true,
        };
        let listed = f.store.apply_summary(&summary(Some(wire)), false).unwrap();
        assert_eq!(listed.unwrap().audit, Some(notice(false)));
        let listed = f.store.apply_summary(&summary(None), false).unwrap();
        assert_eq!(listed.unwrap().audit, None, "audit is off");
    }

    #[test]
    fn the_own_status_is_kept_until_audit_is_off() {
        let mut f = fixture();
        assert_eq!(f.store.audit_status().unwrap(), None);
        let status = AuditSelf {
            enabled: true,
            opt_out_available: true,
            opted_out: true,
        };
        assert!(f.store.set_audit_status(Some(status)).unwrap());
        assert!(!f.store.set_audit_status(Some(status)).unwrap());
        assert_eq!(f.store.audit_status().unwrap(), Some(status));
        f.store.set_audit_status(None).unwrap();
        assert_eq!(f.store.audit_status().unwrap(), None);
    }

    #[test]
    fn a_database_from_schema_five_upgrades_and_keeps_its_rows() {
        let scratch = Scratch::new();
        let (me, peer, conversation) = (
            push_domain::UserId::new(),
            push_domain::UserId::new(),
            ConversationId::new(),
        );
        let mut conn = Connection::open(scratch.database()).unwrap();
        migrate(&mut conn, &SCHEMA_STEPS[..5]).unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('owner', ?1)",
            params![bytes(me.0)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation (id, kind, peer_id, hidden) VALUES (?1, 1, ?2, 1)",
            params![bytes(conversation.0), bytes(peer.0)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO contact (user_id, state) VALUES (?1, 3)",
            params![bytes(peer.0)],
        )
        .unwrap();
        drop(conn);

        let mut store = Store::open(&scratch.database(), None).unwrap();
        let upgraded = store.conversation(conversation).unwrap().unwrap();
        assert!(upgraded.hidden);
        assert_eq!(upgraded.audit, None);
        assert_eq!(
            store.contacts().unwrap(),
            [Contact::new(peer, ContactState::Accepted)]
        );
        let changed = store.apply_audit(conversation, notice(true)).unwrap();
        assert_eq!(changed.unwrap().audit, Some(notice(true)));
        assert_eq!(store.audit_status().unwrap(), None);
    }

    #[test]
    fn the_latest_schema_opens_again_and_an_older_sdk_refuses_it() {
        let scratch = Scratch::new();
        drop(Store::open(&scratch.database(), None).unwrap());
        let mut store = Store::open(&scratch.database(), None).unwrap();
        store.set_audit_status(None).unwrap();
        drop(store);
        let mut conn = Connection::open(scratch.database()).unwrap();
        let older = migrate(&mut conn, &SCHEMA_STEPS[..9]);
        let Err(SdkError::Storage(refused)) = older else {
            panic!("an SDK with schema 9 opened schema 10: {older:?}");
        };
        assert!(refused.contains("newer SDK (schema 10)"), "{refused}");
    }

    fn live_flags(
        id: ConversationId,
        hidden: bool,
        audit: Option<AuditDisclosure>,
    ) -> v1::ConversationFlags {
        v1::ConversationFlags {
            conversation_id: bytes(id.0),
            hidden,
            peer_deleted: false,
            audit: audit.map(|audit| v1::AuditDisclosure {
                recorded: audit.recorded,
                retention_days: audit.retention_days,
                reason: v1::AuditReason::MemberAudited.into(),
                self_opted_out: audit.self_opted_out,
            }),
        }
    }

    fn summary_of(f: &crate::store::tests::Fixture, id: ConversationId) -> v1::ConversationSummary {
        v1::ConversationSummary {
            conversation_id: bytes(id.0),
            kind: v1::ConversationKind::Direct.into(),
            members: vec![bytes(f.me.0), bytes(f.peer.0)],
            ..Default::default()
        }
    }

    #[test]
    fn early_flags_wait_outside_the_listings_until_the_conversation_is_stored() {
        let mut f = fixture();
        let early = ConversationId::new();
        let pending = f
            .store
            .apply_live_flags(early, &live_flags(early, true, Some(notice(true))));
        assert!(matches!(pending.unwrap(), Flagged::Pending));
        let listed = f.store.conversations().unwrap();
        assert!(listed.iter().all(|conversation| conversation.id != early));
        assert_eq!(f.store.conversation(early).unwrap(), None);

        let stored = f
            .store
            .apply_summary(&summary_of(&f, early), true)
            .unwrap()
            .unwrap();
        assert_eq!(
            (stored.kind, stored.hidden),
            (ConversationKind::Direct, true)
        );
        assert_eq!(
            stored.audit,
            Some(notice(true)),
            "the waiting notice applies"
        );

        let delivered = ConversationId::new();
        f.store
            .apply_live_flags(delivered, &live_flags(delivered, false, Some(notice(true))))
            .unwrap();
        let message = entry(delivered, f.peer, 1, v1::EntryKind::Message);
        f.store.apply_deliver(&message).unwrap();
        let stored = f.store.conversation(delivered).unwrap().unwrap();
        assert_eq!(stored.audit, Some(notice(true)), "a delivery stores it too");
    }

    #[test]
    fn a_listing_asked_after_early_flags_replaces_them() {
        let mut f = fixture();
        let early = ConversationId::new();
        f.store
            .apply_live_flags(early, &live_flags(early, true, Some(notice(true))))
            .unwrap();
        let stored = f
            .store
            .apply_summary(&summary_of(&f, early), false)
            .unwrap()
            .unwrap();
        assert_eq!((stored.hidden, stored.audit), (false, None));
    }

    #[test]
    fn live_flags_change_hidden_and_the_notice_in_one_update() {
        let mut f = fixture();
        let flags = live_flags(f.conversation, true, Some(notice(true)));
        let Flagged::Changed(changed) = f.store.apply_live_flags(f.conversation, &flags).unwrap()
        else {
            panic!("not changed");
        };
        assert_eq!((changed.hidden, changed.audit), (true, Some(notice(true))));
        let again = f.store.apply_live_flags(f.conversation, &flags).unwrap();
        assert!(matches!(again, Flagged::Unchanged));
        let without = live_flags(f.conversation, true, None);
        let kept = f.store.apply_live_flags(f.conversation, &without).unwrap();
        assert!(
            matches!(kept, Flagged::Unchanged),
            "no notice keeps the stored one"
        );
    }

    #[test]
    fn a_deleted_peer_waiting_after_a_direct_opened_notice_stays_deleted() {
        let mut f = fixture();
        let early = ConversationId::new();
        assert_eq!(f.store.apply_audit(early, notice(true)).unwrap(), None);
        let deleted = v1::ConversationFlags {
            peer_deleted: true,
            ..live_flags(early, false, None)
        };
        f.store.apply_live_flags(early, &deleted).unwrap();
        let stored = f
            .store
            .apply_summary(&summary_of(&f, early), true)
            .unwrap()
            .unwrap();
        assert!(stored.peer_deleted);
        assert_eq!(stored.audit, Some(notice(true)));
    }
}
