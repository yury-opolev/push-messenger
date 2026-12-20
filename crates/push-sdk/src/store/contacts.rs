//! The user's relationships, with the audit notice the server last gave for each.

use push_domain::UserId;
use rusqlite::params;

use super::{Store, bytes, uuid_at};
use crate::SdkError;
use crate::audit::AuditDisclosure;
use crate::model::{Contact, ContactState};

impl Store {
    pub fn contacts(&self) -> Result<Vec<Contact>, SdkError> {
        let mut statement = self.conn.prepare(
            "SELECT user_id, state, audit FROM contact WHERE state <> 0 ORDER BY user_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Contact {
                user_id: UserId(uuid_at(row, 0)?),
                state: ContactState::from_code(row.get(1)?),
                audit: AuditDisclosure::from_code(row.get(2)?),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records a relationship and its notice; true if either changed.
    pub fn set_contact(&mut self, contact: Contact) -> Result<bool, SdkError> {
        let changed = self.conn.execute(
            "INSERT INTO contact (user_id, state, audit) VALUES (?1, ?2, ?3)
             ON CONFLICT (user_id) DO UPDATE SET state = excluded.state, audit = excluded.audit
             WHERE state <> excluded.state OR audit IS NOT excluded.audit",
            params![
                bytes(contact.user_id.0),
                contact.state.code(),
                contact.audit.map(AuditDisclosure::code)
            ],
        )?;
        Ok(changed > 0)
    }

    /// A relationship from a `ContactEvent`, which carries no notice. A request the user may
    /// accept, and an accepted contact, keep the notice already known; any other state
    /// drops it. The relationship as stored, if it changed.
    pub fn apply_contact_event(&mut self, contact: Contact) -> Result<Option<Contact>, SdkError> {
        let changed = self.conn.execute(
            "INSERT INTO contact (user_id, state) VALUES (?1, ?2)
             ON CONFLICT (user_id) DO UPDATE SET state = excluded.state,
                 audit = CASE WHEN excluded.state IN (2, 3) THEN audit END
             WHERE state <> excluded.state OR (audit IS NOT NULL AND excluded.state NOT IN (2, 3))",
            params![bytes(contact.user_id.0), contact.state.code()],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let audit = self.conn.query_row(
            "SELECT audit FROM contact WHERE user_id = ?1",
            params![bytes(contact.user_id.0)],
            |row| row.get(0),
        )?;
        Ok(Some(Contact {
            audit: AuditDisclosure::from_code(audit),
            ..contact
        }))
    }

    /// Replaces every relationship with a listing; the ones that changed.
    pub fn replace_contacts(&mut self, listed: &[Contact]) -> Result<Vec<Contact>, SdkError> {
        let mut changed = Vec::new();
        for contact in self.contacts()? {
            if !listed.iter().any(|other| other.user_id == contact.user_id) {
                let none = Contact::new(contact.user_id, ContactState::None);
                if self.set_contact(none)? {
                    changed.push(none);
                }
            }
        }
        for contact in listed {
            if self.set_contact(*contact)? {
                changed.push(*contact);
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use crate::audit::AuditReason;
    use crate::store::tests::fixture;

    use super::*;

    #[test]
    fn contacts_follow_the_listing() {
        let mut f = fixture();
        let other = UserId::new();
        let accepted = Contact::new(f.peer, ContactState::Accepted);
        assert!(f.store.set_contact(accepted).unwrap());
        assert!(!f.store.set_contact(accepted).unwrap());
        let asked = Contact::new(other, ContactState::RequestedIn);
        let changed = f.store.replace_contacts(&[asked]).unwrap();
        assert_eq!(changed, [Contact::new(f.peer, ContactState::None), asked]);
        assert_eq!(f.store.contacts().unwrap(), [asked]);
    }

    #[test]
    fn a_contact_keeps_its_audit_notice_until_the_next_one() {
        let mut f = fixture();
        let notice = AuditDisclosure {
            recorded: true,
            retention_days: 365,
            reason: AuditReason::MemberAudited,
            self_opted_out: false,
        };
        let asked = Contact {
            audit: Some(notice),
            ..Contact::new(f.peer, ContactState::RequestedIn)
        };
        assert!(f.store.set_contact(asked).unwrap());
        assert_eq!(f.store.contacts().unwrap(), [asked]);
        assert!(
            !f.store.set_contact(asked).unwrap(),
            "the same notice again"
        );
        let cleared = Contact::new(f.peer, ContactState::RequestedIn);
        assert!(f.store.set_contact(cleared).unwrap(), "the notice went");
        assert_eq!(f.store.contacts().unwrap(), [cleared]);
    }

    #[test]
    fn a_contact_event_keeps_the_notice_while_it_still_applies() {
        let mut f = fixture();
        let notice = AuditDisclosure {
            recorded: true,
            retention_days: 365,
            reason: AuditReason::MemberAudited,
            self_opted_out: false,
        };
        let redeemed = Contact {
            audit: Some(notice),
            ..Contact::new(f.peer, ContactState::Accepted)
        };
        assert!(f.store.set_contact(redeemed).unwrap());
        let late = Contact::new(f.peer, ContactState::Accepted);
        assert_eq!(
            f.store.apply_contact_event(late).unwrap(),
            None,
            "the same state"
        );
        assert_eq!(f.store.contacts().unwrap(), [redeemed]);

        let asked = Contact {
            audit: Some(notice),
            ..Contact::new(f.peer, ContactState::RequestedIn)
        };
        f.store.set_contact(asked).unwrap();
        let accepted = f.store.apply_contact_event(late).unwrap();
        assert_eq!(accepted, Some(redeemed), "accepting keeps what was shown");
        for state in [
            ContactState::Blocked,
            ContactState::None,
            ContactState::RequestedOut,
        ] {
            f.store.set_contact(asked).unwrap();
            let ended = f
                .store
                .apply_contact_event(Contact::new(f.peer, state))
                .unwrap();
            assert_eq!(ended, Some(Contact::new(f.peer, state)), "{state:?}");
        }
    }
}
