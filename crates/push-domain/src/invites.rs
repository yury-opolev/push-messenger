//! Invite links and QR codes (spec §5.5).
//!
//! A code is ten characters of Crockford base32: 50 random bits. That is plenty because
//! the gateway limits `RedeemInvite` to 20 an hour per user and 60 per IP, in Redis
//! across every gateway, and refuses it while Redis cannot count (spec §5.5): guessing one
//! live code among a million would take about a billion attempts.

use chrono::TimeDelta;
use push_audit::record::system::ContactChange;
use uuid::Uuid;

use crate::audit::{self, AuditDisclosure, ContactStep};
use crate::clock::Clock;
use crate::contacts::{are_contacts, contact_changed, set_contact};
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::model::{ContactState, Invite, InviteRecord};
use crate::notify::Notifier;
use crate::service::Messaging;
use crate::sessions::refuse_sessions;
use crate::store::{InsertOutcome, Store, Tx};
use crate::validation::{ValidationError, validate_invite};

/// Crockford's base32 alphabet: digits and letters without I, L, O and U.
const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Characters in an invite code.
const CODE_LEN: usize = 10;

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Creates an invite that `user` can share as a link or QR code. It lasts `expires_in`
    /// and can be redeemed `max_uses` times.
    ///
    /// A new code that collides with an existing one (about one chance in 10^15 per stored
    /// invite) fails with the retryable `Conflict`.
    pub async fn create_invite(
        &self,
        user: UserId,
        expires_in: TimeDelta,
        max_uses: u32,
    ) -> DomainResult<Invite> {
        validate_invite(expires_in, max_uses)?;
        let mut tx = self.store.begin().await?;
        if !tx.user_exists(user).await? {
            return Err(DomainError::UnknownUser);
        }
        // An invite would make contacts past the owner's policy (spec 2026-11-06 agent
        // connections D4).
        if tx.agent_owner(user).await?.is_some() {
            return Err(DomainError::NotAllowed);
        }
        let record = InviteRecord {
            code: invite_code(Uuid::new_v4()),
            user_id: user,
            expires_at: self.clock.now() + expires_in,
            max_uses,
            uses: 0,
            revoked_at: None,
        };
        let invite = Invite::from(&record);
        if tx.insert_invite(record.clone()).await? == InsertOutcome::Duplicate {
            return Err(DomainError::Conflict);
        }
        audit::invite_issued(&mut tx, self.moment(), &record).await?;
        tx.commit().await?;
        Ok(invite)
    }

    /// Revokes one of `user`'s invites. Revoking again does nothing. Someone else's code,
    /// or an unknown one, is `InviteNotFound`.
    pub async fn revoke_invite(&self, user: UserId, code: &str) -> DomainResult<()> {
        let code = normalize_code(code).ok_or(DomainError::InviteNotFound)?;
        let mut tx = self.store.begin().await?;
        let mut invite = tx
            .lock_invite(&code)
            .await?
            .filter(|invite| invite.user_id == user)
            .ok_or(DomainError::InviteNotFound)?;
        if invite.revoked_at.is_none() {
            invite.revoked_at = Some(self.clock.now());
            audit::invite_revoked(&mut tx, self.moment(), &invite).await?;
            tx.update_invite(invite).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    /// The creator of the invite that `redeemer` may redeem, so a client can show who it
    /// is, and whether their chat would be recorded, before redeeming. It changes
    /// nothing and is refused exactly as [`Self::redeem_invite`] would be, so it reveals
    /// nothing more. It takes the invite's lock for a moment, as a redeem does.
    pub async fn preview_invite(&self, redeemer: UserId, code: &str) -> DomainResult<UserId> {
        let code = normalize_code(code).ok_or(DomainError::InviteNotFound)?;
        let mut tx = self.store.begin().await?;
        let checked = check_invite(&mut tx, redeemer, &code, self.clock.now()).await;
        tx.rollback().await?;
        Ok(checked?.creator())
    }

    /// Makes `redeemer` and the creator of the invite accepted contacts (spec §5.5):
    /// sharing the code is the consent. Returns the creator.
    ///
    /// An unknown, revoked, expired or used-up code is `InviteNotFound`, and so is a code
    /// whose creator has blocked the redeemer: redeeming is not an oracle and never
    /// reveals a block. A redeemer who has blocked the creator gets `Blocked`. Users who
    /// are already contacts succeed without using up the invite. Any pending request
    /// between the two is replaced by the accepted contact.
    pub async fn redeem_invite(&self, redeemer: UserId, code: &str) -> DomainResult<UserId> {
        match self.redeem_invite_seen(redeemer, code, None).await? {
            Redeem::Contact(creator) => Ok(creator),
            // Without a confirmation, no notice is checked.
            Redeem::NoticeChanged(_) => Err(DomainError::Conflict),
        }
    }

    /// [`Self::redeem_invite`], for a redeemer who confirmed the audit notice that showed
    /// whether their chat would be recorded: `confirmed` is its `recorded`. When the notice
    /// differs now, the redeem changes nothing and returns the current notice. The check
    /// runs in the redeem's transaction, before the invite is used. With audit off, or
    /// for users who are contacts already, nothing is checked.
    pub async fn redeem_invite_seen(
        &self,
        redeemer: UserId,
        code: &str,
        confirmed: Option<bool>,
    ) -> DomainResult<Redeem> {
        let code = normalize_code(code).ok_or(DomainError::InviteNotFound)?;
        let mut tx = self.store.begin().await?;
        let checked = check_invite(&mut tx, redeemer, &code, self.clock.now()).await?;
        let Checked::Usable(mut invite) = checked else {
            tx.rollback().await?;
            return Ok(Redeem::Contact(checked.creator()));
        };
        let creator = invite.user_id;
        let seen = (redeemer, creator, confirmed);
        if let Some(now) = audit::notice_changed(&mut tx, self.moment(), seen).await? {
            tx.rollback().await?;
            return Ok(Redeem::NoticeChanged(now));
        }

        let accepted = Some(ContactState::Accepted);
        let mut events = Vec::new();
        for (owner, peer) in [(creator, redeemer), (redeemer, creator)] {
            if set_contact(&mut tx, owner, peer, accepted).await? {
                events.push(contact_changed(owner, peer, accepted));
            }
        }
        invite.uses += 1;
        tx.update_invite(invite).await?;
        let step = ContactStep::new(redeemer, creator, ContactChange::Accepted).invite(&code);
        audit::contact_changed(&mut tx, self.moment(), step).await?;
        crate::agents::owner_events(&mut tx, &mut events).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(Redeem::Contact(creator))
    }
}

/// What a redeem did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redeem {
    /// The creator of the invite, now a contact.
    Contact(UserId),
    /// The audit notice changed since the redeemer confirmed it: this is the current one.
    /// Nothing changed.
    NoticeChanged(AuditDisclosure),
}

/// What redeeming an invite would do.
enum Checked {
    /// Make the redeemer and the creator contacts, using the invite once.
    Usable(InviteRecord),
    /// Nothing: they are contacts already.
    Contacts(UserId),
}

impl Checked {
    fn creator(&self) -> UserId {
        match self {
            Self::Usable(invite) => invite.user_id,
            Self::Contacts(creator) => *creator,
        }
    }
}

/// The checks of a redeem, under the invite's lock and the pair's lock. See
/// [`Messaging::redeem_invite`] for what each refusal means.
async fn check_invite<T: Tx>(
    tx: &mut T,
    redeemer: UserId,
    code: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> DomainResult<Checked> {
    let invite = tx
        .lock_invite(code)
        .await?
        .filter(|invite| invite.is_usable(now))
        .ok_or(DomainError::InviteNotFound)?;
    let creator = invite.user_id;
    if creator == redeemer {
        return Err(ValidationError::SelfTarget.into());
    }
    if !tx.user_exists(redeemer).await? {
        return Err(DomainError::UnknownUser);
    }
    refuse_sessions(tx, &[redeemer]).await?;
    tx.lock_contact_pair(creator, redeemer).await?;
    if tx.get_contact(creator, redeemer).await? == Some(ContactState::Blocked) {
        return Err(DomainError::InviteNotFound);
    }
    if tx.get_contact(redeemer, creator).await? == Some(ContactState::Blocked) {
        return Err(DomainError::Blocked);
    }
    if are_contacts(tx, creator, redeemer).await? {
        return Ok(Checked::Contacts(creator));
    }
    // An agent's invite from before agents' policies counts for nothing.
    if tx.agent_owner(creator).await?.is_some() {
        return Err(DomainError::InviteNotFound);
    }
    Ok(Checked::Usable(invite))
}

/// The invite code made from the 50 lowest bits of `random`. A version 4 UUID has 62
/// random bits there.
fn invite_code(random: Uuid) -> String {
    let (_, bits) = random.as_u64_pair();
    (0..CODE_LEN)
        .map(|index| char::from(CODE_ALPHABET[((bits >> (5 * index)) & 31) as usize]))
        .collect()
}

/// A code as typed by a person, in canonical form: upper case, without `-` or spaces, with
/// Crockford's look-alikes read as digits (`I` and `L` as `1`, `O` as `0`). `None` if it
/// cannot be a code.
fn normalize_code(typed: &str) -> Option<String> {
    let code: String = typed
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| match c.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            other => other,
        })
        .collect();
    let valid = code.len() == CODE_LEN && code.bytes().all(|b| CODE_ALPHABET.contains(&b));
    valid.then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_takes_five_bits_per_character_from_the_lowest_bits() {
        let counting = (0..10u128).fold(0, |bits, index| bits | (index << (5 * index)));
        assert_eq!(invite_code(Uuid::from_u128(counting)), "0123456789");
        assert_eq!(invite_code(Uuid::from_u128(0)), "0000000000");
        assert_eq!(invite_code(Uuid::from_u128(u128::MAX)), "ZZZZZZZZZZ");
    }

    #[test]
    fn new_codes_use_only_the_alphabet() {
        for _ in 0..100 {
            let code = invite_code(Uuid::new_v4());
            assert_eq!(normalize_code(&code), Some(code));
        }
    }

    #[test]
    fn typed_codes_are_normalized() {
        assert_eq!(normalize_code("abcd-efgh jk"), Some("ABCDEFGHJK".into()));
        assert_eq!(normalize_code("o1il0OIL23"), Some("0111001123".into()));
    }

    #[test]
    fn impossible_codes_are_refused() {
        assert_eq!(normalize_code("ABCDEFGHJ"), None);
        assert_eq!(normalize_code("ABCDEFGHJKM"), None);
        assert_eq!(normalize_code("ABCDEFGHJU"), None);
        assert_eq!(normalize_code("ABCDEFGHJ!"), None);
    }
}
