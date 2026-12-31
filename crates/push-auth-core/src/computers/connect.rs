//! Connecting a computer: its key and a code together make it a computer of the person who made
//! the code.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use super::ComputerSettings;
use super::approval::{STOP_WAITING, stop_others, store_waiting};
use super::changes::{Changed, report, send_notice};
use super::grants::lock_person;
use super::life::tell_owner;
use crate::Auth;
use crate::agent_key::computer::Purpose;
use crate::error::AuthError;
use crate::outbox::{ComputerChange, ConnectedBy};
use crate::rules;
use crate::service::is_violation;
use crate::tokens::refresh_hash;

/// What a computer shows besides its key. No Debug: it holds the code.
#[derive(Clone, Copy)]
pub(crate) enum ConnectProof<'a> {
    /// The code from the browser, and the secret behind its challenge.
    Granted { code: &'a str, verifier: &'a str },
    /// A code that the person typed, and the name of the computer.
    Typed { code: &'a str, name: &'a str },
}

impl ConnectProof<'_> {
    fn way(&self) -> ConnectedBy {
        match self {
            Self::Granted { .. } => ConnectedBy::Browser,
            Self::Typed { .. } => ConnectedBy::Code,
        }
    }
}

/// A used code: whose it was, the name for the computer, and the device that made the code.
pub(super) struct UsedCode {
    pub owner: Uuid,
    pub name: String,
    pub device: Uuid,
}

impl Auth {
    /// Connects the computer that signed `token`, with the code from the browser. Connecting a
    /// computer of the same person again keeps it, with the new name. After a typed code the
    /// computer waits: the answer is `ApprovalNeeded`, and the code is used up.
    pub(crate) async fn connect_computer(
        &self,
        token: &str,
        proof: ConnectProof<'_>,
    ) -> Result<Uuid, AuthError> {
        let settings = self.computer_settings()?;
        let by = proof.way();
        if by == ConnectedBy::Code && !settings.typed_codes {
            return Err(AuthError::EnrollmentInvalid);
        }
        let assertion = self
            .use_computer_assertion(token, &Purpose::Connect)
            .await?;
        let key = assertion.thumbprint.as_str();
        // One that is over holds neither its key nor its place.
        self.end_unused_computers().await?;
        let mut tx = self.pool.begin().await?;
        // The key before the account, as an agent's enrollment does.
        lock_key(&mut tx, key).await?;
        let used = use_code(&mut tx, key, proof).await?;
        check_place(&mut tx, (used.owner, key), settings).await?;
        if by == ConnectedBy::Code {
            let computer = store_waiting(&mut tx, key, &used).await?;
            tell_owner(&mut tx, used.owner).await?;
            tx.commit().await?;
            log_waiting(computer, used.owner);
            return Err(AuthError::ApprovalNeeded);
        }
        let is_new = !is_connected(&mut tx, (used.owner, key)).await?;
        let computer = store_computer(&mut tx, key, &used).await?;
        stop_others(&mut tx, key, used.owner).await?;
        let changed = Changed {
            computer,
            owner: used.owner,
            key,
            name: &used.name,
        };
        report(&mut tx, &changed, ComputerChange::Connected { by, is_new }).await?;
        if is_new {
            send_notice(&mut tx, (used.owner, &used.name), by).await?;
        }
        tx.commit().await?;
        log_connected(computer, used.owner, by);
        Ok(computer)
    }
}

/// Puts everything about one key in a row, until the transaction ends.
pub(super) async fn lock_key(connection: &mut PgConnection, key: &str) -> Result<(), AuthError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("computer:{key}"))
        .execute(connection)
        .await?;
    Ok(())
}

pub(super) fn log_connected(computer: Uuid, owner: Uuid, by: ConnectedBy) {
    tracing::info!(
        target: "security", event = "auth.computer.connected",
        computer_id = %computer, owner_user_id = %owner, by = by.as_str(),
        "a computer was connected"
    );
}

fn log_waiting(computer: Uuid, owner: Uuid) {
    tracing::info!(
        target: "security", event = "auth.computer.approval_needed",
        computer_id = %computer, owner_user_id = %owner, "a computer waits for its owner"
    );
}

/// Uses up the code if everything about it fits. Every refusal is the same answer, and a
/// refused code stays: a wrong key or verifier must not spend the code of somebody else.
async fn use_code(
    connection: &mut PgConnection,
    key: &str,
    proof: ConnectProof<'_>,
) -> Result<UsedCode, AuthError> {
    let (code, typed_name) = match proof {
        ConnectProof::Granted { code, .. } => (code, None),
        ConnectProof::Typed { code, name } => (code, Some(rules::device_name(name)?)),
    };
    let hash = refresh_hash(code);
    let owner: Uuid =
        sqlx::query_scalar("SELECT owner_user_id FROM auth.computer_grant WHERE code_hash = $1")
            .bind(hash.as_slice())
            .fetch_optional(&mut *connection)
            .await?
            .ok_or(AuthError::EnrollmentInvalid)?;
    lock_person(&mut *connection, owner)
        .await
        .map_err(no_such_owner)?;
    let challenge = match proof {
        ConnectProof::Granted { verifier, .. } => {
            Some(URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())))
        }
        ConnectProof::Typed { .. } => None,
    };
    let bound_key = challenge.as_ref().map(|_| key);
    let (granted_name, device): (Option<String>, Uuid) = sqlx::query_as(
        "DELETE FROM auth.computer_grant g USING auth.device d WHERE g.code_hash = $1 \
         AND g.expires_at > clock_timestamp() AND g.challenge IS NOT DISTINCT FROM $2 \
         AND g.key_thumbprint IS NOT DISTINCT FROM $3 \
         AND d.device_id = g.consent_device_id AND d.revoked_at IS NULL \
         RETURNING g.name, g.consent_device_id",
    )
    .bind(hash.as_slice())
    .bind(challenge)
    .bind(bound_key)
    .fetch_optional(connection)
    .await?
    .ok_or(AuthError::EnrollmentInvalid)?;
    let name = typed_name
        .or(granted_name)
        .ok_or(AuthError::EnrollmentInvalid)?;
    Ok(UsedCode {
        owner,
        name,
        device,
    })
}

/// A code of a disabled person opens nothing, and does not say why.
fn no_such_owner(error: AuthError) -> AuthError {
    match error {
        AuthError::NotFound => AuthError::EnrollmentInvalid,
        other => other,
    }
}

/// Refuses a new computer when the person has the most allowed. One that waits has a place too.
/// The account is locked.
async fn check_place(
    connection: &mut PgConnection,
    (owner, key): (Uuid, &str),
    settings: &ComputerSettings,
) -> Result<(), AuthError> {
    let (limit, waiting) = (settings.per_person, settings.waiting());
    let others: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM auth.computer c \
         JOIN auth.user_account a ON a.user_id = c.owner_user_id WHERE c.owner_user_id = $1 \
         AND (c.ended_at IS NULL OR {waiting}) AND c.key_thumbprint <> $2"
    ))
    .bind(owner)
    .bind(key)
    .fetch_one(connection)
    .await?;
    if others >= i64::from(limit) {
        return Err(AuthError::TooManyComputers { limit });
    }
    Ok(())
}

/// Whether the key is a connected computer of this person already. The key is locked.
async fn is_connected(
    connection: &mut PgConnection,
    (owner, key): (Uuid, &str),
) -> Result<bool, AuthError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth.computer \
         WHERE owner_user_id = $1 AND key_thumbprint = $2 AND ended_at IS NULL)",
    )
    .bind(owner)
    .bind(key)
    .fetch_one(connection)
    .await?)
}

/// The computer of this person with this key: a new one, or the earlier one again.
async fn store_computer(
    connection: &mut PgConnection,
    key: &str,
    used: &UsedCode,
) -> Result<Uuid, AuthError> {
    sqlx::query_scalar(&format!(
        "INSERT INTO auth.computer AS known \
         (computer_id, owner_user_id, name, key_thumbprint, connected_by, is_new) \
         VALUES ($1, $2, $3, $4, 'browser', true) ON CONFLICT ON CONSTRAINT computer_owner_key DO UPDATE \
         SET name = EXCLUDED.name, last_used_at = now(), ended_at = NULL, ended_reason = NULL, \
         connected_by = 'browser', was_connected = true, {STOP_WAITING}, \
         is_new = known.is_new OR known.ended_at IS NOT NULL RETURNING computer_id"
    ))
    .bind(Uuid::now_v7())
    .bind(used.owner)
    .bind(&used.name)
    .bind(key)
    .fetch_one(connection)
    .await
    .map_err(|error| {
        if is_violation(&error, "computer_connected_key") {
            AuthError::IdentityInUse
        } else {
            error.into()
        }
    })
}
