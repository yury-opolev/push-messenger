//! The codes that connect a computer: one that the browser hands over, and one that a person
//! types.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::Auth;
use crate::agents::HUMAN_ACCOUNT;
use crate::devices::{Caller, check_signed_in};
use crate::error::AuthError;
use crate::rules::{self, Invalid};
use crate::tokens::{new_refresh_token, refresh_hash};

/// How long a code from the browser works.
pub(super) const GRANT_SECONDS: u32 = 120;
/// How long a typed code works.
pub(super) const TYPED_CODE_SECONDS: u32 = 600;
/// The length of 32 bytes in base64url.
const HASH_CHARS: usize = 43;

/// What the person agreed to on the connect page.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GrantRequest<'a> {
    pub name: &'a str,
    pub key_thumbprint: &'a str,
    /// The SHA-256 of the program's verifier, in base64url.
    pub challenge: &'a str,
}

// No Debug: this is the only copy of the code.
pub(crate) struct ComputerCode {
    pub code: String,
    pub expires_at: DateTime<Utc>,
}

impl Auth {
    /// A code for the computer with this key, which only the holder of the verifier can use.
    pub(crate) async fn grant_computer(
        &self,
        owner: Caller,
        request: GrantRequest<'_>,
    ) -> Result<ComputerCode, AuthError> {
        let name = rules::device_name(request.name)?;
        check_hash("key_thumbprint", request.key_thumbprint)?;
        check_hash("challenge", request.challenge)?;
        let bound = GrantRequest {
            name: &name,
            ..request
        };
        self.new_computer_code(owner, Some(bound), GRANT_SECONDS)
            .await
    }

    /// A code that a person types into the program. Not found when typed codes are off.
    pub(crate) async fn computer_enrollment_code(
        &self,
        owner: Caller,
    ) -> Result<ComputerCode, AuthError> {
        if !self.computer_settings()?.typed_codes {
            return Err(AuthError::NotFound);
        }
        self.new_computer_code(owner, None, TYPED_CODE_SECONDS)
            .await
    }

    async fn new_computer_code(
        &self,
        owner: Caller,
        bound: Option<GrantRequest<'_>>,
        seconds: u32,
    ) -> Result<ComputerCode, AuthError> {
        self.computer_settings()?;
        sqlx::query("DELETE FROM auth.computer_grant WHERE expires_at <= clock_timestamp()")
            .execute(&self.pool)
            .await?;
        let mut tx = self.pool.begin().await?;
        lock_person(&mut tx, owner.user_id).await?;
        check_signed_in(&mut tx, owner.device_id).await?;
        let code = new_refresh_token();
        let expires_at = sqlx::query_scalar(
            "INSERT INTO auth.computer_grant (code_hash, owner_user_id, consent_device_id, name, \
             key_thumbprint, challenge, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp() + make_interval(secs => $7)) \
             RETURNING expires_at",
        )
        .bind(refresh_hash(&code).as_slice())
        .bind(owner.user_id)
        .bind(owner.device_id)
        .bind(bound.map(|request| request.name))
        .bind(bound.map(|request| request.key_thumbprint))
        .bind(bound.map(|request| request.challenge))
        .bind(f64::from(seconds))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ComputerCode { code, expires_at })
    }
}

impl Auth {
    /// Not found for a caller that is no person: an agent has no computers.
    pub(super) async fn require_person(&self, caller: Caller) -> Result<(), AuthError> {
        let mut connection = self.pool.acquire().await?;
        lock_person(&mut connection, caller.user_id).await
    }
}

/// Locks the account of a person who may use the service. For everybody else, an agent too,
/// there are no computers here.
pub(super) async fn lock_person(
    connection: &mut PgConnection,
    user_id: Uuid,
) -> Result<(), AuthError> {
    let is_person: Option<bool> = sqlx::query_scalar(&format!(
        "SELECT {HUMAN_ACCOUNT} AND a.email_verified_at IS NOT NULL AND a.disabled_at IS NULL \
         FROM auth.user_account a WHERE user_id = $1 FOR UPDATE"
    ))
    .bind(user_id)
    .fetch_optional(connection)
    .await?;
    match is_person {
        Some(true) => Ok(()),
        _ => Err(AuthError::NotFound),
    }
}

fn check_hash(field: &'static str, value: &str) -> Result<(), AuthError> {
    let is_base64url = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
    if value.len() == HASH_CHARS && value.bytes().all(is_base64url) {
        return Ok(());
    }
    Err(AuthError::Invalid(Invalid {
        field,
        reason: "expected 32 bytes in base64url without padding",
    }))
}
