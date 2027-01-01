//! Room for one more open session. Sessions that are closed stay open for the server until the
//! archive takes them, so the one that is offline longest makes room before anybody is refused.

use std::collections::BTreeSet;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use super::life::tell_owner;
use crate::Auth;
use crate::error::AuthError;
use crate::outbox::{self, Event};
use crate::tokens::ACCESS_TOKEN_TTL;

/// A session that asked for its agent, or registered a device, this lately may be connecting.
const STARTING: Duration = Duration::from_secs(60);
/// How much later than the end of its access token a device may renew.
pub(super) const RENEWAL_MARGIN: Duration = Duration::from_secs(5 * 60);

/// A session agent, and for how long it was not here, longest first.
type Away = (Uuid, DateTime<Utc>, DateTime<Utc>);

impl Auth {
    /// Archives as many sessions as one more needs, and refuses when too few are offline. The
    /// owner is locked.
    pub(super) async fn make_room(
        &self,
        connection: &mut PgConnection,
        owner: Uuid,
        limit: u16,
    ) -> Result<(), AuthError> {
        let open: Vec<Away> = sqlx::query_as(
            "SELECT s.user_id, now(), greatest(s.created_at, s.woken_at, \
             (SELECT max(d.last_seen_at) FROM auth.device d WHERE d.user_id = s.user_id)) AS here \
             FROM auth.session_agent s JOIN auth.user_account a USING (user_id) \
             WHERE a.owner_user_id = $1 AND a.disabled_at IS NULL AND s.archived_at IS NULL \
             ORDER BY here, s.user_id",
        )
        .bind(owner)
        .fetch_all(&mut *connection)
        .await?;
        let surplus = (open.len() + 1).saturating_sub(usize::from(limit));
        if surplus == 0 {
            return Ok(());
        }
        let mut offline = self.offline_of(&open).await;
        if offline.len() < surplus {
            return Err(AuthError::SessionLimit);
        }
        offline.truncate(surplus);
        let archived: Vec<(Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
            "UPDATE auth.session_agent SET archived_at = clock_timestamp() \
             WHERE user_id = ANY($1) RETURNING user_id, $2, archived_at",
        )
        .bind(&offline)
        .bind(owner)
        .fetch_all(&mut *connection)
        .await?;
        tracing::info!(count = archived.len(), "sessions archived to make room");
        tell_archived(connection, &archived).await
    }

    /// The sessions of `open` that are not connected. When nobody can tell, one that missed the
    /// renewal of its token is not.
    async fn offline_of(&self, open: &[Away]) -> Vec<Uuid> {
        let ids: Vec<Uuid> = open.iter().map(|(id, ..)| *id).collect();
        let connected = match &self.places {
            Some(places) => places.taken(&ids).await,
            None => None,
        };
        let gone_after = match connected {
            Some(_) => STARTING,
            None => ACCESS_TOKEN_TTL + RENEWAL_MARGIN,
        };
        let gone_after = TimeDelta::from_std(gone_after).unwrap_or(TimeDelta::MAX);
        let is_connected = |index: usize| {
            let connected = connected.as_ref().and_then(|all| all.get(index));
            connected.copied().unwrap_or(false)
        };
        let offline = open
            .iter()
            .enumerate()
            .filter(|(index, (_, now, here))| !is_connected(*index) && *now - *here > gone_after);
        offline.map(|(_, (id, ..))| *id).collect()
    }
}

/// Tells message-svc and the owners of the sessions that were archived: each with its owner and
/// the time.
pub(super) async fn tell_archived(
    connection: &mut PgConnection,
    archived: &[(Uuid, Uuid, DateTime<Utc>)],
) -> Result<(), AuthError> {
    let mut owners = BTreeSet::new();
    for (user_id, owner_user_id, archived_at) in archived {
        let event = Event::SessionArchived {
            user_id: *user_id,
            owner_user_id: *owner_user_id,
            archived: true,
            changed_at: *archived_at,
        };
        outbox::write(&mut *connection, &event).await?;
        owners.insert(*owner_user_id);
    }
    for owner in owners {
        tell_owner(&mut *connection, owner).await?;
    }
    Ok(())
}
