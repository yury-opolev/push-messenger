//! The life of a connected computer: the owner's list, its name, and how it ends.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::ComputerSettings;
use super::approval::{Approval, STOP_WAITING, stop_waiting};
use super::changes::{Changed, report};
use crate::Auth;
use crate::agent_key::computer::Purpose;
use crate::devices::{Caller, revoke_devices};
use crate::error::AuthError;
use crate::outbox::{self, ComputerChange, EndedBy, Event};
use crate::rules;

/// How a computer stands now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComputerState {
    Connected,
    /// It is refused until its owner signs in as a person again.
    OwnerSignInNeeded,
    /// It was not used for too long.
    Expired,
    Disconnected,
    /// It is not connected, and waits until its owner approves it.
    ApprovalNeeded,
}

/// A computer as its owner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComputerInfo {
    pub computer_id: Uuid,
    pub name: String,
    pub key_thumbprint: String,
    pub connected_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    pub state: ComputerState,
    /// Its session agents that are not archived.
    pub sessions: i64,
    /// `browser` or `code`; `None` when it was connected before that was written down.
    pub connected_by: Option<String>,
    /// Its owner has not seen it yet.
    pub is_new: bool,
    /// A typed code was used and its owner may approve that now.
    pub approval: Option<Approval>,
}

/// The computer that has a key.
pub(super) struct KeyedComputer {
    pub computer_id: Uuid,
    pub owner: Uuid,
    pub state: ComputerState,
}

/// The state of `auth.computer AS c` of `auth.user_account AS a`. `$1` is the days without use,
/// `$2` the days without a sign-in of the owner. The times count here, so a computer is over at
/// once and not only after a sweep.
pub(super) const STATE: &str = "CASE WHEN c.ended_reason = 'disconnected' THEN 'disconnected' \
     WHEN c.ended_reason = 'expired' OR c.last_used_at <= now() - make_interval(days => $1) \
     THEN 'expired' \
     WHEN $2 > 0 AND a.signed_in_at <= now() - make_interval(days => $2) \
     THEN 'owner_sign_in_needed' ELSE 'connected' END";

impl ComputerState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::OwnerSignInNeeded => "owner_sign_in_needed",
            Self::Expired => "expired",
            Self::Disconnected => "disconnected",
            Self::ApprovalNeeded => "approval_needed",
        }
    }

    fn parse(text: &str) -> Result<Self, AuthError> {
        [
            Self::Connected,
            Self::OwnerSignInNeeded,
            Self::Expired,
            Self::Disconnected,
            Self::ApprovalNeeded,
        ]
        .into_iter()
        .find(|state| state.as_str() == text)
        .ok_or(AuthError::Unavailable)
    }
}

impl Auth {
    /// The computers of a person, oldest first. One that expired stays, so the person learns why it
    /// stopped. One that was disconnected is left out, unless it left before its owner saw it: a
    /// stranger's computer must not hide itself. One that waits for approval is there.
    pub(crate) async fn computers_of(&self, owner: Caller) -> Result<Vec<ComputerInfo>, AuthError> {
        let settings = self.computer_settings()?;
        let (unused_days, owner_days) = settings.days();
        let waiting = settings.waiting();
        let rows = sqlx::query(&format!(
            "SELECT c.computer_id, \
             CASE WHEN c.ended_at IS NOT NULL AND {waiting} THEN c.waiting_name ELSE c.name END, \
             c.key_thumbprint, c.created_at, c.last_used_at, \
             CASE WHEN c.ended_at IS NOT NULL AND {waiting} THEN 'approval_needed' \
             ELSE {STATE} END, \
             (SELECT count(*) FROM auth.session_agent s JOIN auth.user_account m USING (user_id) \
             WHERE s.computer_id = c.computer_id AND s.archived_at IS NULL AND m.disabled_at IS NULL), \
             c.connected_by, c.is_new, \
             CASE WHEN {waiting} THEN c.waiting_name END, c.waiting_until \
             FROM auth.computer c JOIN auth.user_account a ON a.user_id = c.owner_user_id \
             WHERE c.owner_user_id = $3 \
             AND (c.ended_reason IS DISTINCT FROM 'disconnected' OR c.is_new OR {waiting}) \
             ORDER BY c.computer_id"
        ))
        .bind(unused_days)
        .bind(owner_days)
        .bind(owner.user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(ComputerInfo {
                    computer_id: row.get(0),
                    name: row.get(1),
                    key_thumbprint: row.get(2),
                    connected_at: row.get(3),
                    last_used_at: row.get(4),
                    state: ComputerState::parse(row.get(5))?,
                    sessions: row.get(6),
                    connected_by: row.get(7),
                    is_new: row.get(8),
                    approval: row.get::<Option<String>, _>(9).map(|name| Approval {
                        name,
                        expires_at: row.get(10),
                    }),
                })
            })
            .collect()
    }

    pub(crate) async fn rename_computer(
        &self,
        owner: Caller,
        computer: Uuid,
        name: &str,
    ) -> Result<(), AuthError> {
        self.computer_settings()?;
        let name = rules::device_name(name)?;
        let mut tx = self.pool.begin().await?;
        let key: Option<String> = sqlx::query_scalar(
            "UPDATE auth.computer SET name = $3 WHERE computer_id = $1 AND owner_user_id = $2 \
             AND ended_reason IS DISTINCT FROM 'disconnected' RETURNING key_thumbprint",
        )
        .bind(computer)
        .bind(owner.user_id)
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?;
        let changed = Changed {
            computer,
            owner: owner.user_id,
            key: &key.ok_or(AuthError::NotFound)?,
            name: &name,
        };
        report(&mut tx, &changed, ComputerChange::Renamed).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The owner disconnects a computer, or declines one that waits and is not connected.
    pub(crate) async fn disconnect_computer(
        &self,
        owner: Caller,
        computer: Uuid,
    ) -> Result<(), AuthError> {
        if self.decline_computer(owner, computer).await? {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        lock_owner(&mut tx, owner.user_id).await?;
        let ended = sqlx::query_as(&format!(
            "UPDATE auth.computer \
             SET ended_at = now(), ended_reason = 'disconnected', is_new = false, {STOP_WAITING} \
             WHERE computer_id = $1 AND owner_user_id = $2 \
             AND ended_reason IS DISTINCT FROM 'disconnected' RETURNING key_thumbprint, name"
        ))
        .bind(computer)
        .bind(owner.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let ended = ended.ok_or(AuthError::NotFound)?;
        finish(&mut tx, (computer, owner.user_id), ended, EndedBy::Owner).await?;
        tx.commit().await?;
        log_disconnected(computer, EndedBy::Owner);
        Ok(())
    }

    /// A computer disconnects itself. It returns which computer that was.
    pub(crate) async fn disconnect_by_key(&self, token: &str) -> Result<Uuid, AuthError> {
        let assertion = self
            .use_computer_assertion(token, &Purpose::Disconnect)
            .await?;
        let mut tx = self.pool.begin().await?;
        let found = self
            .computer_with_key(&mut tx, &assertion.thumbprint)
            .await?;
        let computer = found.computer_id;
        match found.state {
            ComputerState::Disconnected => return Err(AuthError::ComputerDisconnected),
            ComputerState::Expired => return Err(AuthError::ComputerExpired),
            ComputerState::ApprovalNeeded => return Err(AuthError::ApprovalNeeded),
            // Leaving needs no sign-in of the owner.
            ComputerState::Connected | ComputerState::OwnerSignInNeeded => {}
        }
        lock_owner(&mut tx, found.owner).await?;
        let ended = sqlx::query_as(&format!(
            "UPDATE auth.computer \
             SET ended_at = now(), ended_reason = 'disconnected', {STOP_WAITING} \
             WHERE computer_id = $1 AND ended_at IS NULL RETURNING key_thumbprint, name"
        ))
        .bind(computer)
        .fetch_optional(&mut *tx)
        .await?;
        // Its owner was faster.
        let ended = ended.ok_or(AuthError::ComputerDisconnected)?;
        finish(&mut tx, (computer, found.owner), ended, EndedBy::Computer).await?;
        tx.commit().await?;
        log_disconnected(computer, EndedBy::Computer);
        Ok(computer)
    }

    /// The computer with this key: the connected one, or else the one that ended last. One that
    /// was never connected is not known here, whether it waits or not.
    pub(super) async fn computer_with_key(
        &self,
        connection: &mut PgConnection,
        key: &str,
    ) -> Result<KeyedComputer, AuthError> {
        let (unused_days, owner_days) = self.computer_settings()?.days();
        let row = sqlx::query(&format!(
            "SELECT c.computer_id, c.owner_user_id, {STATE} FROM auth.computer c \
             JOIN auth.user_account a ON a.user_id = c.owner_user_id WHERE c.key_thumbprint = $3 \
             AND c.was_connected ORDER BY c.ended_at DESC NULLS FIRST LIMIT 1"
        ))
        .bind(unused_days)
        .bind(owner_days)
        .bind(key)
        .fetch_optional(connection)
        .await?
        .ok_or(AuthError::ComputerNotConnected)?;
        Ok(KeyedComputer {
            computer_id: row.get(0),
            owner: row.get(1),
            state: ComputerState::parse(row.get(2))?,
        })
    }

    /// Ends the computers that were not used for too long, and returns how many. That frees
    /// their keys and their places.
    pub(crate) async fn end_unused_computers(&self) -> Result<u64, AuthError> {
        let (unused_days, _) = self.computer_settings()?.days();
        let unused: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT computer_id, owner_user_id FROM auth.computer \
             WHERE ended_at IS NULL AND last_used_at <= now() - make_interval(days => $1)",
        )
        .bind(unused_days)
        .fetch_all(&self.pool)
        .await?;
        let mut ended = 0;
        for (computer, owner) in unused {
            if self.end_if_unused(computer, owner).await? {
                ended += 1;
            }
        }
        Ok(ended)
    }

    /// Ends one computer, unless it was used or ended meanwhile.
    async fn end_if_unused(&self, computer: Uuid, owner: Uuid) -> Result<bool, AuthError> {
        let (unused_days, _) = self.computer_settings()?.days();
        let mut tx = self.pool.begin().await?;
        lock_owner(&mut tx, owner).await?;
        let ended = sqlx::query_as(
            "UPDATE auth.computer SET ended_at = now(), ended_reason = 'expired' \
             WHERE computer_id = $2 AND ended_at IS NULL \
             AND last_used_at <= now() - make_interval(days => $1) \
             RETURNING key_thumbprint, name",
        )
        .bind(unused_days)
        .bind(computer)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(ended) = ended else {
            return Ok(false);
        };
        finish(&mut tx, (computer, owner), ended, EndedBy::Time).await?;
        tx.commit().await?;
        tracing::info!(
            target: "security", event = "auth.computer.expired", computer_id = %computer,
            "a computer was not used for too long"
        );
        Ok(true)
    }
}

impl ComputerSettings {
    /// The days without use and without a sign-in of the owner, as the database takes them.
    pub(super) fn days(&self) -> (i32, i32) {
        (
            i32::from(self.unused_days),
            i32::from(self.owner_sign_in_days),
        )
    }

    /// The computers with signed-in sessions whose owner stayed away too long, and the owner.
    pub(super) async fn computers_without_owner(
        &self,
        pool: &PgPool,
    ) -> Result<Vec<(Uuid, Uuid)>, AuthError> {
        Ok(sqlx::query_as(
            "SELECT DISTINCT c.computer_id, c.owner_user_id FROM auth.computer c \
             JOIN auth.user_account a ON a.user_id = c.owner_user_id \
             JOIN auth.session_agent s USING (computer_id) \
             JOIN auth.device d ON d.user_id = s.user_id AND d.revoked_at IS NULL \
             WHERE $1 > 0 AND a.signed_in_at <= now() - make_interval(days => $1)",
        )
        .bind(i32::from(self.owner_sign_in_days))
        .fetch_all(pool)
        .await?)
    }

    pub(super) async fn is_owner_away(
        &self,
        connection: &mut PgConnection,
        owner: Uuid,
    ) -> Result<bool, AuthError> {
        Ok(sqlx::query_scalar(
            "SELECT $1 > 0 AND signed_in_at <= now() - make_interval(days => $1) \
             FROM auth.user_account WHERE user_id = $2",
        )
        .bind(i32::from(self.owner_sign_in_days))
        .bind(owner)
        .fetch_one(connection)
        .await?)
    }

    /// The state of the computer of a session agent; none for another account, and while its owner
    /// may not sign in.
    pub(super) async fn state_of_session(
        &self,
        connection: &mut PgConnection,
        agent: Uuid,
        is_password_on: bool,
    ) -> Result<Option<ComputerState>, AuthError> {
        let (unused_days, owner_days) = self.days();
        let state: Option<String> = sqlx::query_scalar(&format!(
            "SELECT {STATE} FROM auth.session_agent s JOIN auth.computer c USING (computer_id) \
             JOIN auth.user_account a ON a.user_id = c.owner_user_id \
             WHERE s.user_id = $3 AND a.disabled_at IS NULL \
             AND ($4 OR a.password_hash IS NULL)"
        ))
        .bind(unused_days)
        .bind(owner_days)
        .bind(agent)
        .bind(is_password_on)
        .fetch_optional(connection)
        .await?;
        state.as_deref().map(ComputerState::parse).transpose()
    }
}

/// Tells the owner's devices, once this commits, to read the computers and sessions again.
pub(super) async fn tell_owner(
    connection: &mut PgConnection,
    owner: Uuid,
) -> Result<(), AuthError> {
    let event = Event::ComputersChanged { user_id: owner };
    outbox::write(connection, &event).await?;
    Ok(())
}

/// The owner first, then agents, then devices: the order of every change to them.
pub(super) async fn lock_owner(
    connection: &mut PgConnection,
    owner: Uuid,
) -> Result<(), AuthError> {
    sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
        .bind(owner)
        .execute(connection)
        .await?;
    Ok(())
}

/// Ends every connected computer of a person, whose account the caller has locked, with the codes
/// for computers and the waits, and returns the computers. One that connects at that moment is
/// either seen here or finds no valid code. One that its owner has not seen stays marked as new.
pub(crate) async fn end_all_computers(
    connection: &mut PgConnection,
    owner: Uuid,
    by: EndedBy,
) -> Result<Vec<Uuid>, AuthError> {
    let ended: Vec<(Uuid, String, String)> = sqlx::query_as(&format!(
        "UPDATE auth.computer \
         SET ended_at = now(), ended_reason = 'disconnected', {STOP_WAITING} \
         WHERE owner_user_id = $1 AND ended_at IS NULL \
         RETURNING computer_id, key_thumbprint, name"
    ))
    .bind(owner)
    .fetch_all(&mut *connection)
    .await?;
    let computers: Vec<Uuid> = ended.iter().map(|(computer, ..)| *computer).collect();
    sign_out_sessions(&mut *connection, &computers).await?;
    for (computer, key, name) in &ended {
        let changed = Changed {
            computer: *computer,
            owner,
            key,
            name,
        };
        report(&mut *connection, &changed, ComputerChange::Ended(by)).await?;
    }
    sqlx::query("DELETE FROM auth.computer_grant WHERE owner_user_id = $1")
        .bind(owner)
        .execute(&mut *connection)
        .await?;
    stop_waiting(connection, owner).await?;
    Ok(computers)
}

/// Revokes the devices of every session agent of these computers, which closes their connections.
/// The agents are locked first, so a registration in between is either seen here or refused.
pub(super) async fn sign_out_sessions(
    connection: &mut PgConnection,
    computers: &[Uuid],
) -> Result<(), AuthError> {
    let agents: Vec<Uuid> = sqlx::query_scalar(
        "SELECT a.user_id FROM auth.user_account a JOIN auth.session_agent s USING (user_id) \
         WHERE s.computer_id = ANY($1) ORDER BY a.user_id FOR UPDATE OF a",
    )
    .bind(computers)
    .fetch_all(&mut *connection)
    .await?;
    let devices: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT user_id, device_id FROM auth.device WHERE user_id = ANY($1) \
         AND revoked_at IS NULL ORDER BY device_id FOR UPDATE",
    )
    .bind(&agents)
    .fetch_all(&mut *connection)
    .await?;
    revoke_devices(connection, &devices).await
}

/// What follows the end of a computer: its sessions are signed out, and the end is reported.
async fn finish(
    connection: &mut PgConnection,
    (computer, owner): (Uuid, Uuid),
    (key, name): (String, String),
    by: EndedBy,
) -> Result<(), AuthError> {
    sign_out_sessions(connection, &[computer]).await?;
    let changed = Changed {
        computer,
        owner,
        key: &key,
        name: &name,
    };
    report(connection, &changed, ComputerChange::Ended(by)).await
}

/// Tells the security log about [`end_all_computers`], after the commit.
pub(crate) fn log_all_disconnected(computers: &[Uuid], by: EndedBy) {
    for computer in computers {
        log_disconnected(*computer, by);
    }
}

fn log_disconnected(computer: Uuid, by: EndedBy) {
    let by = by.as_str();
    tracing::info!(
        target: "security", event = "auth.computer.disconnected", computer_id = %computer, by,
        "a computer was disconnected"
    );
}
