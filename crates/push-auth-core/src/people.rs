//! What the operator changes about a person (spec 2026-12-18 invitations and admins, 7.4
//! and 7.4a): the admin flag, which says who may use the admin routes on the public
//! listener, and whether the account is disabled.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::agents::HUMAN_ACCOUNT;
use crate::computers::life::{end_all_computers, log_all_disconnected};
use crate::devices::revoke_devices;
use crate::error::AuthError;
use crate::invitations::revoke_waiting_by;
use crate::outbox::EndedBy;
use crate::rules::Invalid;
use crate::service::Auth;
use crate::signed_out::record_sign_out;

/// A person and whether they are an admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminFlag {
    pub user_id: Uuid,
    pub handle: String,
    pub is_admin: bool,
}

impl AdminFlag {
    pub fn to_json(&self) -> Value {
        json!({
            "user_id": self.user_id,
            "handle": self.handle,
            "is_admin": self.is_admin,
        })
    }
}

/// A person the operator disabled, and what that ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disabled {
    pub user_id: Uuid,
    pub handle: String,
    pub disabled_at: DateTime<Utc>,
    pub devices_revoked: u64,
    /// Whether they were an admin until now. For the security log, not the answer.
    pub was_admin: bool,
    /// How many of their waiting invitations were revoked. For the security log too.
    pub invitations_revoked: u64,
}

impl Disabled {
    pub fn to_json(&self) -> Value {
        json!({
            "user_id": self.user_id,
            "handle": self.handle,
            "disabled_at": self.disabled_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "devices_revoked": self.devices_revoked,
        })
    }
}

/// Who owns an agent, as an admin sees it. A disabled owner is still named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnerRef {
    pub user_id: Uuid,
    pub handle: String,
    pub display_name: String,
    pub disabled: bool,
}

/// An enrolled, enabled agent and its owner, in the admin's agent list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListedAgent {
    pub user_id: Uuid,
    pub handle: String,
    pub display_name: String,
    pub owner: OwnerRef,
}

impl ListedAgent {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "user_id": self.user_id,
            "handle": self.handle,
            "display_name": self.display_name,
            "owner": {
                "user_id": self.owner.user_id,
                "handle": self.owner.handle,
                "display_name": self.owner.display_name,
                "disabled": self.owner.disabled,
            },
        })
    }
}

impl Auth {
    /// Whether `user_id` may use the admin routes: a person (not an agent, and not an app
    /// account, which also says `user`) who is enabled, verified and has the admin flag.
    pub(crate) async fn is_active_admin(&self, user_id: Uuid) -> Result<bool, AuthError> {
        let is_admin = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM auth.user_account a WHERE a.user_id = $1 \
             AND {HUMAN_ACCOUNT} AND a.disabled_at IS NULL AND a.email_verified_at IS NOT NULL \
             AND a.is_admin)"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(is_admin)
    }

    /// Up to `limit` enrolled, enabled agents with an id above `after`, in id order, each
    /// with its owner, whether the owner is enabled or not.
    pub(crate) async fn agents_page(
        &self,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<ListedAgent>, AuthError> {
        let rows = sqlx::query(
            "SELECT a.user_id, a.handle::text, a.display_name, o.user_id, o.handle::text, \
             o.display_name, o.disabled_at IS NOT NULL \
             FROM auth.user_account a JOIN auth.user_account o ON o.user_id = a.owner_user_id \
             WHERE a.kind = 'agent' AND a.disabled_at IS NULL AND a.email_verified_at IS NOT NULL \
             AND ($1::uuid IS NULL OR a.user_id > $1) ORDER BY a.user_id LIMIT $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|row| ListedAgent {
                user_id: row.get(0),
                handle: row.get(1),
                display_name: row.get(2),
                owner: OwnerRef {
                    user_id: row.get(3),
                    handle: row.get(4),
                    display_name: row.get(5),
                    disabled: row.get(6),
                },
            })
            .collect())
    }

    /// The owner of `agent`, if it is an enrolled, enabled agent; none for a pending or
    /// deleted agent, a person or an unknown id. The admin history routes name this owner
    /// to message-svc, which then finds the agent owned.
    pub(crate) async fn owner_of_agent(&self, agent: Uuid) -> Result<Option<Uuid>, AuthError> {
        let owner = sqlx::query_scalar(
            "SELECT owner_user_id FROM auth.user_account WHERE user_id = $1 AND kind = 'agent' \
             AND disabled_at IS NULL AND email_verified_at IS NOT NULL",
        )
        .bind(agent)
        .fetch_optional(&self.pool)
        .await?;
        Ok(owner.flatten())
    }

    /// The flag of `user_id`; `UserNotFound` if there is no such account.
    pub async fn admin_flag(&self, user_id: Uuid) -> Result<AdminFlag, AuthError> {
        let row =
            sqlx::query("SELECT handle::text, is_admin FROM auth.user_account WHERE user_id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(AuthError::UserNotFound)?;
        Ok(AdminFlag {
            user_id,
            handle: row.get(0),
            is_admin: row.get(1),
        })
    }

    /// Sets the flag of `user_id` and answers it with the old value. An agent or an app account
    /// cannot be an admin; for an agent the check constraint backs this up. Nor can a disabled
    /// person be made one, so the flag is off when they are enabled again.
    pub async fn set_admin_flag(
        &self,
        user_id: Uuid,
        is_admin: bool,
    ) -> Result<(AdminFlag, bool), AuthError> {
        let mut transaction = self.pool.begin().await?;
        let row = sqlx::query(&format!(
            "SELECT a.handle::text, a.is_admin, {HUMAN_ACCOUNT}, a.disabled_at IS NOT NULL \
             FROM auth.user_account a WHERE a.user_id = $1 FOR UPDATE"
        ))
        .bind(user_id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(AuthError::UserNotFound)?;
        let (handle, old, is_person): (String, bool, bool) = (row.get(0), row.get(1), row.get(2));
        if !is_person {
            return Err(AuthError::Invalid(Invalid {
                field: "is_admin",
                reason: "only a person can be an admin",
            }));
        }
        if is_admin && row.get::<bool, _>(3) {
            return Err(AuthError::Invalid(Invalid {
                field: "is_admin",
                reason: "a disabled person cannot be an admin",
            }));
        }
        sqlx::query("UPDATE auth.user_account SET is_admin = $2 WHERE user_id = $1")
            .bind(user_id)
            .bind(is_admin)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok((
            AdminFlag {
                user_id,
                handle,
                is_admin,
            },
            old,
        ))
    }

    /// Disables `user_id`: the account can no longer sign in, is no admin, and its waiting
    /// invitations and every device are revoked (`device.revoked` for each). The connected
    /// computers end, with their sessions. What was issued up to now signs nobody in after the
    /// person is enabled again. A second call
    /// changes nothing. message-svc is not told that the person is deleted: the history
    /// stays. An agent is `Invalid`.
    ///
    /// The account row is locked first, as a new device, a refresh and a new invitation do,
    /// so none of those slips in between; then the invitations, then the agents of sessions,
    /// then the devices in a fixed order.
    pub async fn disable_person(&self, user_id: Uuid) -> Result<Disabled, AuthError> {
        let mut transaction = self.pool.begin().await?;
        let was_admin = lock_ownerless_account(&mut transaction, user_id).await?;
        let (handle, disabled_at) = sqlx::query_as(
            "UPDATE auth.user_account \
             SET disabled_at = coalesce(disabled_at, clock_timestamp()), is_admin = false \
             WHERE user_id = $1 RETURNING handle::text, disabled_at",
        )
        .bind(user_id)
        .fetch_one(&mut *transaction)
        .await?;
        record_sign_out(&mut transaction, user_id).await?;
        let invitations_revoked = revoke_waiting_by(&mut transaction, user_id).await?;
        let computers = end_all_computers(&mut transaction, user_id, EndedBy::Operator).await?;
        let devices: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT user_id, device_id FROM auth.device WHERE user_id = $1 \
             AND revoked_at IS NULL ORDER BY device_id FOR UPDATE",
        )
        .bind(user_id)
        .fetch_all(&mut *transaction)
        .await?;
        revoke_devices(&mut transaction, &devices).await?;
        transaction.commit().await?;
        log_all_disconnected(&computers, EndedBy::Operator);
        Ok(Disabled {
            user_id,
            handle,
            disabled_at,
            devices_revoked: devices.len() as u64,
            was_admin,
            invitations_revoked,
        })
    }

    /// Lets a disabled person sign in again, on a new device: the id and the handle. The
    /// admin flag stays off, and the devices and computers stay ended. That is made sure here
    /// too, for a person whom a replica of the previous version disabled. An agent is `Invalid`.
    pub async fn enable_person(&self, user_id: Uuid) -> Result<(Uuid, String), AuthError> {
        let mut transaction = self.pool.begin().await?;
        lock_ownerless_account(&mut transaction, user_id).await?;
        let mut computers = Vec::new();
        if is_disabled(&mut transaction, user_id).await? {
            computers = end_all_computers(&mut transaction, user_id, EndedBy::Operator).await?;
        }
        let handle = sqlx::query_scalar(
            "UPDATE auth.user_account SET disabled_at = NULL, signed_out_at = \
             greatest(signed_out_at, floor(extract(epoch FROM disabled_at))::bigint) \
             WHERE user_id = $1 RETURNING handle::text",
        )
        .bind(user_id)
        .fetch_one(&mut *transaction)
        .await?;
        transaction.commit().await?;
        log_all_disconnected(&computers, EndedBy::Operator);
        Ok((user_id, handle))
    }
}

async fn is_disabled(connection: &mut PgConnection, user_id: Uuid) -> Result<bool, AuthError> {
    let query = "SELECT disabled_at IS NOT NULL FROM auth.user_account WHERE user_id = $1";
    let is_disabled = sqlx::query_scalar(query).bind(user_id);
    Ok(is_disabled.fetch_one(connection).await?)
}

/// Locks the row of an account that has no owner and answers its admin flag; an agent is
/// `Invalid`.
async fn lock_ownerless_account(
    connection: &mut PgConnection,
    user_id: Uuid,
) -> Result<bool, AuthError> {
    let (is_agent, is_admin): (bool, bool) = sqlx::query_as(
        "SELECT kind = 'agent', is_admin FROM auth.user_account WHERE user_id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(connection)
    .await?
    .ok_or(AuthError::UserNotFound)?;
    if is_agent {
        return Err(AuthError::Invalid(Invalid {
            field: "user_id",
            reason: "an agent is deleted, not disabled: use delete-agent",
        }));
    }
    Ok(is_admin)
}
