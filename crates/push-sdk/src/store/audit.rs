//! The audit disclosure the store keeps (docs/audit-trail.md): each conversation's notice
//! and the user's own status.

use push_domain::ConversationId;
use rusqlite::{OptionalExtension, params};

use super::{Store, bytes};
use crate::SdkError;
use crate::audit::{AuditDisclosure, AuditSelf};
use crate::model::Conversation;

/// A conversation's and a contact's audit notice, packed as [`AuditDisclosure::code`];
/// NULL while the server sets none.
pub(super) const SCHEMA_V6: &str = "
ALTER TABLE conversation ADD COLUMN audit INTEGER;
ALTER TABLE contact ADD COLUMN audit INTEGER;
";

impl Store {
    /// A conversation's audit notice, from `ConversationFlags` or `DirectOpened`. A
    /// conversation not stored yet is kept with it until a listing tells the rest. The
    /// conversation if it changed.
    pub fn apply_audit(
        &mut self,
        id: ConversationId,
        audit: AuditDisclosure,
    ) -> Result<Option<Conversation>, SdkError> {
        let changed = self.conn.execute(
            "INSERT INTO conversation (id, audit) VALUES (?1, ?2)
             ON CONFLICT (id) DO UPDATE SET audit = excluded.audit
             WHERE audit IS NOT excluded.audit",
            params![bytes(id.0), audit.code()],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.conversation(id)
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
        let kept = f.store.apply_audit(early, notice(true)).unwrap().unwrap();
        assert_eq!(
            (kept.kind, kept.audit),
            (ConversationKind::Unknown, Some(notice(true)))
        );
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
    fn schema_six_opens_again_and_an_older_sdk_refuses_it() {
        let scratch = Scratch::new();
        drop(Store::open(&scratch.database(), None).unwrap());
        let mut store = Store::open(&scratch.database(), None).unwrap();
        store.set_audit_status(None).unwrap();
        drop(store);
        let mut conn = Connection::open(scratch.database()).unwrap();
        let older = migrate(&mut conn, &SCHEMA_STEPS[..5]);
        let Err(SdkError::Storage(refused)) = older else {
            panic!("an SDK with schema 5 opened schema 6: {older:?}");
        };
        assert!(refused.contains("newer SDK (schema 6)"), "{refused}");
    }
}
