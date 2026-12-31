//! Owner consent, bounded reservations, and agent deletion that releases its identity.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::agent_deletion::{lock_owned_agent, log_released, remove_agent};
use crate::computers::sessions::tell_of_session;
use crate::devices::{Caller, check_signed_in};
use crate::error::AuthError;
use crate::external::ExternalRegistration;
use crate::identity::{AGENT_KEY_PROVIDER, AGENT_PROVIDERS, ENTRA_APP_PROVIDER, Principal};
use crate::outbox::{self, Event};
use crate::rules;
use crate::service::Auth;
use crate::tokens::{new_refresh_token, refresh_hash};

pub(crate) const ENROLLMENT_SECONDS: i64 = 600;

// Deliberately no Debug: this is the only copy of the enrollment secret.
pub(crate) struct Reservation {
    pub user_id: Uuid,
    pub enrollment_code: String,
    pub expires_at: DateTime<Utc>,
}

/// Global expiry commits before any operation takes owner, account or device locks.
/// Keeping its agent-row locks in a caller's transaction would invert that order.
/// Accepting a pool, not a connection, prevents cleanup inside such a transaction.
pub(crate) async fn expire(pool: &PgPool) -> Result<(), AuthError> {
    sqlx::query(
        "DELETE FROM auth.user_account a USING auth.agent_enrollment e \
         WHERE a.user_id = e.user_id AND a.email_verified_at IS NULL \
         AND e.expires_at <= clock_timestamp()",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Ends the unused codes of an owner whose account the caller has locked. They count as expired, so
/// their places and handles are free again. Enrolled agents stay as they are.
pub(crate) async fn end_codes(
    connection: &mut PgConnection,
    owner_id: Uuid,
) -> Result<(), AuthError> {
    sqlx::query(
        "UPDATE auth.agent_enrollment e SET expires_at = clock_timestamp() \
         FROM auth.user_account a WHERE a.user_id = e.user_id AND a.owner_user_id = $1 \
         AND e.enrolled_at IS NULL AND e.expires_at > clock_timestamp()",
    )
    .bind(owner_id)
    .execute(connection)
    .await?;
    Ok(())
}

async fn agent_count(connection: &mut PgConnection, owner_id: Uuid) -> Result<i64, AuthError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM auth.user_account a \
         WHERE a.owner_user_id = $1 AND a.disabled_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM auth.session_agent s WHERE s.user_id = a.user_id) \
         AND (a.email_verified_at IS NOT NULL OR EXISTS ( \
             SELECT 1 FROM auth.agent_enrollment e WHERE e.user_id = a.user_id \
             AND e.expires_at > clock_timestamp()))",
    )
    .bind(owner_id)
    .fetch_one(connection)
    .await?)
}

async fn owner(connection: &mut PgConnection, caller: Caller) -> Result<Option<i32>, AuthError> {
    let human: Option<(bool, Option<i32>)> = sqlx::query_as(&format!(
        "SELECT {HUMAN_ACCOUNT} AND a.email_verified_at IS NOT NULL AND a.disabled_at IS NULL, agent_limit \
         FROM auth.user_account a WHERE user_id = $1 FOR UPDATE"
    ))
    .bind(caller.user_id)
    .fetch_optional(&mut *connection)
    .await?;
    let limit = match human {
        Some((true, limit)) => limit,
        _ => return Err(AuthError::EnrollmentNotPermitted),
    };
    // The consent must be from an actual still-active human device, not a supplied UUID.
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth.device WHERE user_id = $1 AND device_id = $2 \
         AND revoked_at IS NULL)",
    )
    .bind(caller.user_id)
    .bind(caller.device_id)
    .fetch_one(connection)
    .await?;
    if !active {
        return Err(AuthError::Unauthorized);
    }
    Ok(limit)
}

/// [`owner`], whose device is still signed in: only that one may make a code.
async fn consenting_owner(
    connection: &mut PgConnection,
    caller: Caller,
) -> Result<Option<i32>, AuthError> {
    let limit = owner(&mut *connection, caller).await?;
    check_signed_in(connection, caller.device_id).await?;
    Ok(limit)
}

/// Locks the owner of a pending agent. While the owner is disabled the code opens nothing,
/// so nobody who was shut out gets a new credential with it.
async fn lock_redeemable_owner(
    connection: &mut PgConnection,
    owner_id: Uuid,
) -> Result<(), AuthError> {
    sqlx::query(
        "SELECT 1 FROM auth.user_account WHERE user_id = $1 AND disabled_at IS NULL FOR UPDATE",
    )
    .bind(owner_id)
    .fetch_optional(connection)
    .await?
    .map(|_| ())
    .ok_or(AuthError::EnrollmentInvalid)
}

/// A code is good while it has not expired and the device that made it is still a signed-in
/// device of the owner; otherwise it answers as a used one. `FOR SHARE` puts a removal of
/// the device, which locks no account, either before this redemption or after it. Call
/// after the account locks.
async fn require_live_code(
    connection: &mut PgConnection,
    unexpired: bool,
    owner_id: Uuid,
    agent_id: Uuid,
) -> Result<(), AuthError> {
    if !unexpired {
        return Err(AuthError::EnrollmentInvalid);
    }
    sqlx::query(
        "SELECT 1 FROM auth.device d JOIN auth.agent_enrollment e \
         ON e.consent_device_id = d.device_id WHERE e.user_id = $1 AND d.user_id = $2 \
         AND d.revoked_at IS NULL FOR SHARE OF d",
    )
    .bind(agent_id)
    .bind(owner_id)
    .fetch_optional(connection)
    .await?
    .map(|_| ())
    .ok_or(AuthError::EnrollmentInvalid)
}

/// The test for a person, on `auth.user_account AS a`: a human account, not an agent and
/// not a linked-only app account. Those predate `kind`, so their default `user` is not a
/// human; the provider list is `AGENT_PROVIDERS`.
pub(crate) const HUMAN_ACCOUNT: &str = "(a.kind = 'user' AND a.owner_user_id IS NULL AND NOT EXISTS ( \
     SELECT 1 FROM auth.external_identity e WHERE e.user_id = a.user_id \
     AND e.provider IN ('entra-app', 'agent-key')))";

impl Auth {
    pub(crate) fn effective_agent_limit(&self, override_limit: Option<i32>) -> u32 {
        if self.agents_per_user == 0 {
            0
        } else {
            override_limit.map_or(self.agents_per_user, |limit| limit as u32)
        }
    }

    /// Locks the same owner row as reservations, so updates and their counts are atomic.
    pub(crate) async fn agent_allowance(
        &self,
        user_id: Uuid,
        change: Option<Option<i32>>,
    ) -> Result<(serde_json::Value, Option<i32>), AuthError> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(bool, Option<i32>)> = sqlx::query_as(&format!(
            "SELECT {HUMAN_ACCOUNT}, agent_limit \
             FROM auth.user_account a WHERE user_id = $1 FOR UPDATE"
        ))
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let (human, old) = row.ok_or(AuthError::UserNotFound)?;
        if !human {
            return Err(AuthError::Invalid(crate::rules::Invalid {
                field: "user_id",
                reason: "agent limits apply only to human accounts",
            }));
        }
        let limit = change.unwrap_or(old);
        if change.is_some() {
            sqlx::query("UPDATE auth.user_account SET agent_limit = $2 WHERE user_id = $1")
                .bind(user_id)
                .bind(limit)
                .execute(&mut *tx)
                .await?;
        }
        let count = agent_count(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok((
            serde_json::json!({
                "user_id": user_id, "agent_limit": limit,
                "effective_limit": self.effective_agent_limit(limit), "agents": count,
            }),
            old,
        ))
    }

    pub(crate) async fn reserve_agent(
        &self,
        caller: Caller,
        handle: &str,
        display_name: &str,
    ) -> Result<Reservation, AuthError> {
        let tenants = self.app_tenants();
        let keys = self.agent_key_offered();
        if tenants.is_none() && !keys {
            return Err(AuthError::EnrollmentNotPermitted);
        }
        let handle = rules::handle(handle)?;
        let display_name = rules::display_name(display_name)?;
        expire(&self.pool).await?;
        let mut tx = self.pool.begin().await?;
        let limit = self.effective_agent_limit(consenting_owner(&mut tx, caller).await?);
        let mut tenant = None;
        if let Some(tenants) = tenants {
            let delegated: Option<String> = sqlx::query_scalar(
                "SELECT issuer FROM auth.external_identity WHERE user_id = $1 AND provider = 'entra'",
            )
            .bind(caller.user_id)
            .fetch_optional(&mut *tx)
            .await?;
            tenant = match delegated {
                Some(issuer) => issuer
                    .parse::<Uuid>()
                    .ok()
                    .filter(|id| tenants.contains(id)),
                None if tenants.len() == 1 => Some(tenants[0]),
                None => None,
            };
        }
        // Without a tenant only `agent-key` can redeem the reservation.
        if tenant.is_none() && !keys {
            return Err(AuthError::EnrollmentNotPermitted);
        }
        let count = agent_count(&mut tx, caller.user_id).await?;
        if count >= i64::from(limit) {
            return Err(AuthError::TooManyAgents { limit, count });
        }
        let user_id = Uuid::now_v7();
        let inserted = sqlx::query(
            "INSERT INTO auth.user_account (user_id, handle, display_name, kind, owner_user_id) \
             VALUES ($1, $2, $3, 'agent', $4) ON CONFLICT (handle) DO NOTHING RETURNING 1",
        )
        .bind(user_id)
        .bind(handle)
        .bind(display_name)
        .bind(caller.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if inserted.is_none() {
            return Err(AuthError::HandleTaken);
        }
        let enrollment_code = new_refresh_token();
        let expires_at = sqlx::query_scalar(
            "INSERT INTO auth.agent_enrollment \
             (user_id, tenant_id, consent_device_id, code_hash, expires_at) \
             VALUES ($1, $2, $3, $4, clock_timestamp() + interval '600 seconds') RETURNING expires_at",
        )
        .bind(user_id)
        .bind(tenant)
        .bind(caller.device_id)
        .bind(refresh_hash(&enrollment_code).as_slice())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Reservation {
            user_id,
            enrollment_code,
            expires_at,
        })
    }

    pub(crate) async fn enroll_agent(
        &self,
        principal: &Principal,
        code: &str,
    ) -> Result<ExternalRegistration, AuthError> {
        let provider = principal.provider.as_str();
        if !AGENT_PROVIDERS.contains(&provider) || self.authenticator(provider).is_none() {
            return Err(AuthError::EnrollmentNotPermitted);
        }
        let principal = principal.checked(provider).ok_or(AuthError::Unauthorized)?;
        let mut tx = self.pool.begin().await?;
        // Identity lock precedes owner locks, serializing even redemptions of different
        // owners' codes for the same identity. The unique key remains the final authority.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!(
                "{}:{}:{}",
                principal.provider, principal.issuer, principal.subject
            ))
            .execute(&mut *tx)
            .await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM auth.external_identity WHERE provider = $1 \
             AND issuer = $2 AND subject = $3)",
        )
        .bind(&principal.provider)
        .bind(&principal.issuer)
        .bind(&principal.subject)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            return Err(AuthError::IdentityInUse);
        }
        if self.agents_per_user == 0 {
            return Err(AuthError::EnrollmentNotPermitted);
        }
        let reservation: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT a.user_id, a.owner_user_id FROM auth.agent_enrollment e \
             JOIN auth.user_account a USING (user_id) WHERE e.code_hash = $1",
        )
        .bind(refresh_hash(code).as_slice())
        .fetch_optional(&mut *tx)
        .await?;
        let (user_id, owner_id) = reservation.ok_or(AuthError::EnrollmentInvalid)?;
        lock_redeemable_owner(&mut tx, owner_id).await?;
        let pending: Option<(Option<Uuid>, bool)> = sqlx::query_as(
            "SELECT e.tenant_id, e.expires_at > clock_timestamp() \
             FROM auth.user_account a JOIN auth.agent_enrollment e USING (user_id) \
             WHERE a.user_id = $1 AND a.disabled_at IS NULL AND a.email_verified_at IS NULL \
             AND e.code_hash = $2 FOR UPDATE OF a",
        )
        .bind(user_id)
        .bind(refresh_hash(code).as_slice())
        .fetch_optional(&mut *tx)
        .await?;
        let (tenant, unexpired) = pending.ok_or(AuthError::EnrollmentInvalid)?;
        require_live_code(&mut tx, unexpired, owner_id, user_id).await?;
        // For `agent-key` the owner's reservation and its code are the authority.
        if principal.provider == ENTRA_APP_PROVIDER
            && tenant.map(|t| t.to_string()).as_deref() != Some(principal.issuer.as_str())
        {
            return Err(AuthError::EnrollmentNotPermitted);
        }
        sqlx::query(
            "INSERT INTO auth.external_identity (identity_id, provider, issuer, subject, user_id) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(&principal.provider)
        .bind(&principal.issuer)
        .bind(&principal.subject)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE auth.user_account SET email_verified_at = now() WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        let azp = if principal.provider == ENTRA_APP_PROVIDER {
            principal
                .claims
                .get("azp")
                .and_then(|v| v.as_str())
                .and_then(|v| Uuid::parse_str(v).ok())
        } else {
            None
        };
        sqlx::query(
            "UPDATE auth.agent_enrollment SET code_hash = NULL, enrolled_at = now(), client_app_id = $2 \
             WHERE user_id = $1",
        )
        .bind(user_id).bind(azp).execute(&mut *tx).await?;
        outbox::write(
            &mut tx,
            &Event::AgentEnrolled {
                user_id,
                owner_user_id: owner_id,
            },
        )
        .await?;
        tx.commit().await?;
        tracing::info!(
            target: "security", event = "auth.agent.enrolled", %user_id,
            owner_user_id = %owner_id, provider = %principal.provider,
            tenant_id = tenant.map(tracing::field::display), client_app_id = ?azp,
            "an owned agent account was enrolled"
        );
        self.sign_in_external(&principal, None).await
    }

    pub(crate) async fn owned_agents(
        &self,
        caller: Caller,
    ) -> Result<(Vec<serde_json::Value>, u32), AuthError> {
        expire(&self.pool).await?;
        let mut tx = self.pool.begin().await?;
        let limit = self.effective_agent_limit(owner(&mut tx, caller).await?);
        // The provider list is `AGENT_PROVIDERS` and that of sessions; a pending agent has no
        // identity yet.
        let rows = sqlx::query(
            "SELECT a.user_id, a.handle::text, a.display_name, a.email_verified_at IS NOT NULL, \
             e.expires_at, e.client_app_id, c.provider, c.subject, m.computer_id, m.name \
             FROM auth.user_account a \
             LEFT JOIN auth.agent_enrollment e USING (user_id) \
             LEFT JOIN auth.session_agent s USING (user_id) \
             LEFT JOIN auth.computer m USING (computer_id) \
             LEFT JOIN LATERAL (SELECT x.provider, x.subject FROM auth.external_identity x \
             WHERE x.user_id = a.user_id AND x.provider IN ('entra-app', 'agent-key', 'session') \
             ORDER BY x.created_at DESC LIMIT 1) c ON true \
             WHERE a.owner_user_id = $1 AND a.disabled_at IS NULL \
             AND (e.user_id IS NOT NULL OR s.user_id IS NOT NULL) AND s.archived_at IS NULL \
             AND (a.email_verified_at IS NOT NULL OR e.expires_at > clock_timestamp()) \
             ORDER BY a.user_id",
        )
        .bind(caller.user_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut agents = Vec::new();
        for row in rows {
            let id: Uuid = row.get(0);
            let devices = sqlx::query(
                "SELECT device_id, name, platform, created_at, last_seen_at FROM auth.device \
                 WHERE user_id = $1 AND revoked_at IS NULL ORDER BY device_id",
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
            let devices: Vec<_> = devices.iter().map(|d| serde_json::json!({
                "device_id": d.get::<Uuid,_>(0), "name": d.get::<String,_>(1),
                "platform": d.get::<String,_>(2), "created_at": d.get::<DateTime<Utc>,_>(3).to_rfc3339(),
                "last_seen_at": d.get::<Option<DateTime<Utc>>,_>(4).map(|at| at.to_rfc3339())
            })).collect();
            let credential: Option<String> = row.get(6);
            let key_thumbprint = (credential.as_deref() == Some(AGENT_KEY_PROVIDER))
                .then(|| row.get::<String, _>(7));
            agents.push(serde_json::json!({
                "user_id": id, "handle": row.get::<String,_>(1),
                "display_name": row.get::<String,_>(2), "kind": "agent",
                "owner_user_id": caller.user_id,
                "state": if row.get::<bool,_>(3) { "active" } else { "pending" },
                "expires_at": if row.get::<bool,_>(3) { None } else { Some(row.get::<DateTime<Utc>,_>(4).to_rfc3339()) },
                "client_app_id": row.get::<Option<Uuid>,_>(5), "credential": credential,
                "key_thumbprint": key_thumbprint, "devices": devices,
                "computer_id": row.get::<Option<Uuid>,_>(8),
                "computer_name": row.get::<Option<String>,_>(9),
            }));
        }
        tx.commit().await?;
        Ok((agents, limit))
    }

    pub(crate) async fn change_agent(
        &self,
        caller: Caller,
        agent: Uuid,
        handle: Option<&str>,
        name: Option<&str>,
        delete: bool,
    ) -> Result<(), AuthError> {
        let handle = handle.map(rules::handle).transpose()?;
        let name = name.map(rules::display_name).transpose()?;
        if !delete && handle.is_none() && name.is_none() {
            return Err(AuthError::Invalid(rules::Invalid {
                field: "body",
                reason: "give display_name, handle or both",
            }));
        }
        expire(&self.pool).await?;
        let mut tx = self.pool.begin().await?;
        owner(&mut tx, caller).await?;
        let is_enrolled = lock_owned_agent(&mut tx, agent, caller.user_id).await?;
        let mut released = Vec::new();
        if delete {
            released = remove_agent(&mut tx, agent, is_enrolled).await?;
        } else {
            let result = sqlx::query(
                "UPDATE auth.user_account SET handle = coalesce($2, handle), \
                 display_name = coalesce($3, display_name) WHERE user_id = $1",
            )
            .bind(agent)
            .bind(handle)
            .bind(name)
            .execute(&mut *tx)
            .await;
            match result {
                Err(e) if crate::service::is_violation(&e, "user_account_handle_key") => {
                    return Err(AuthError::HandleTaken);
                }
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
        }
        tell_of_session(&mut tx, (agent, caller.user_id)).await?;
        tx.commit().await?;
        log_released(agent, caller.user_id, released);
        Ok(())
    }
}
