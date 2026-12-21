//! Records of invites. The code redeems an invite, so the trail never holds it: an id of
//! the trail's own stands for the invite.

use push_audit::record::system::{InviteChange, InviteChanged};
use push_audit::record::{Payload, RecordKind, Timestamp};
use uuid::Uuid;

use super::system::{Moment, parties};
use super::{Draft, rule};
use crate::error::DomainResult;
use crate::model::InviteRecord;
use crate::store::Tx;

/// The trail's id of the invite with `code`. An invite issued while audit was off gets
/// one the first time the trail names it.
pub(super) async fn invite_id<T: Tx>(tx: &mut T, code: &str) -> DomainResult<Uuid> {
    if let Some(id) = tx.audit_invite(code).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    tx.put_audit_invite(code, id).await?;
    Ok(id)
}

/// Queues a new invite, with when it expires and how often it can be redeemed. Call it
/// once the invite is stored.
pub(crate) async fn invite_issued<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    invite: &InviteRecord,
) -> DomainResult<()> {
    let limits = Some((invite.expires_at, invite.max_uses));
    queue_invite(tx, at, invite, (InviteChange::Issued, limits)).await
}

/// Queues the revocation of an invite.
pub(crate) async fn invite_revoked<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    invite: &InviteRecord,
) -> DomainResult<()> {
    queue_invite(tx, at, invite, (InviteChange::Revoked, None)).await
}

type Limits = Option<(chrono::DateTime<chrono::Utc>, u32)>;

async fn queue_invite<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    invite: &InviteRecord,
    (change, limits): (InviteChange, Limits),
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::InviteChanged) else {
        return Ok(());
    };
    let Some(states) = parties(tx, settings, &[invite.user_id]).await? else {
        return Ok(());
    };
    let payload = Payload::InviteChanged(InviteChanged {
        invite_id: invite_id(tx, &invite.code).await?,
        change,
        expires_at: limits.map(|(expires_at, _)| Timestamp(expires_at)),
        max_uses: limits.map(|(_, max_uses)| max_uses),
    });
    let actor = rule::actor(&states, invite.user_id);
    let record = Draft::new(actor, at.now, payload).build(settings);
    super::enqueue(tx, settings, &record).await
}
