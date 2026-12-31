//! Profiles and handles (spec §5.5): the caller's own profile, finding a user by @handle,
//! and the profiles of users the caller shares a contact, a request or a conversation with. Emails
//! are never shown to anyone but their owner.

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::computers::sessions::tell_of_session;
use crate::devices::Caller;
use crate::error::AuthError;
use crate::rules::{self, Invalid};
use crate::service::{Auth, is_violation};

/// What anyone may see of a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicProfile {
    pub user_id: Uuid,
    pub handle: String,
    pub display_name: String,
    pub kind: String,
    pub owner_user_id: Option<Uuid>,
    /// An agent's owner as the owner's own account says now (spec 2026-11-06 agent
    /// connections D10): never set by the agent. `None` for people, tombstones and an
    /// agent whose owner is disabled.
    pub owner_display_name: Option<String>,
    pub owner_handle: Option<String>,
    /// A deleted account: see [`Self::tombstone`].
    pub deleted: bool,
}

impl PublicProfile {
    /// What remains visible of a deleted account: its id and kind, a neutral name ("Deleted
    /// agent" or "Deleted account"), an empty handle and no owner. Nothing a viewer could
    /// not see before.
    pub fn tombstone(user_id: Uuid, kind: String) -> Self {
        let display_name = if kind == "agent" {
            "Deleted agent"
        } else {
            "Deleted account"
        };
        Self {
            user_id,
            handle: String::new(),
            display_name: display_name.to_owned(),
            kind,
            owner_user_id: None,
            owner_display_name: None,
            owner_handle: None,
            deleted: true,
        }
    }

    /// `"deleted"` for a tombstone, else `"active"`.
    pub fn state(&self) -> &'static str {
        if self.deleted { "deleted" } else { "active" }
    }
}

/// The caller's own profile, with their email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnProfile {
    pub user_id: Uuid,
    pub handle: String,
    pub display_name: String,
    /// The account's address; for an Entra ID account the latest address its token
    /// carried (informational), if any.
    pub email: Option<String>,
    pub kind: String,
    pub owner_user_id: Option<Uuid>,
    /// An agent's owner, as on [`PublicProfile`].
    pub owner_display_name: Option<String>,
    pub owner_handle: Option<String>,
    /// Whether the person may use the admin routes (spec 2026-12-18 invitations and admins).
    pub is_admin: bool,
}

/// The owner's current name and handle, joined as `owner` (an enabled account only).
const OWNER_JOIN: &str = "LEFT JOIN auth.user_account AS owner \
     ON owner.user_id = account.owner_user_id AND owner.disabled_at IS NULL";

/// Gives the account this display name. Whether it is another one than before.
async fn set_name(
    connection: &mut PgConnection,
    account: Uuid,
    display_name: &str,
) -> Result<bool, AuthError> {
    let changed = sqlx::query(
        "UPDATE auth.user_account SET display_name = $2 \
         WHERE user_id = $1 AND display_name <> $2",
    )
    .bind(account)
    .bind(display_name)
    .execute(connection)
    .await?;
    Ok(changed.rows_affected() > 0)
}

/// Gives the account this handle. Whether it is another one than before.
async fn set_handle(
    connection: &mut PgConnection,
    account: Uuid,
    handle: &str,
) -> Result<bool, AuthError> {
    let changed = sqlx::query(
        "UPDATE auth.user_account SET handle = $2 WHERE user_id = $1 AND handle <> $2::citext",
    )
    .bind(account)
    .bind(handle)
    .execute(connection)
    .await;
    match changed {
        Ok(changed) => Ok(changed.rows_affected() > 0),
        Err(error) if is_violation(&error, "user_account_handle_key") => {
            Err(AuthError::HandleTaken)
        }
        Err(error) => Err(error.into()),
    }
}

/// The agent of a session changed its own name: its owner's devices hear of it.
async fn tell_of_new_name(connection: &mut PgConnection, account: Uuid) -> Result<(), AuthError> {
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT owner_user_id FROM auth.user_account WHERE user_id = $1")
            .bind(account)
            .fetch_one(&mut *connection)
            .await?;
    match owner {
        Some(owner) => tell_of_session(connection, (account, owner)).await,
        None => Ok(()),
    }
}

impl Auth {
    /// `GET /v1/users/me`.
    pub async fn own_profile(&self, caller: Caller) -> Result<OwnProfile, AuthError> {
        let row = sqlx::query(&format!(
            "SELECT account.handle::text, account.display_name, \
             coalesce(account.email::text, identity.email), account.kind, account.owner_user_id, \
             owner.display_name, owner.handle::text, account.is_admin \
             FROM auth.user_account AS account \
             LEFT JOIN auth.external_identity AS identity ON identity.user_id = account.user_id \
             {OWNER_JOIN} \
             WHERE account.user_id = $1 AND account.disabled_at IS NULL AND account.email_verified_at IS NOT NULL"
        ))
        .bind(caller.user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthError::Unauthorized)?;
        Ok(OwnProfile {
            user_id: caller.user_id,
            handle: row.get(0),
            display_name: row.get(1),
            email: row.get(2),
            kind: row.get(3),
            owner_user_id: row.get(4),
            owner_display_name: row.get(5),
            owner_handle: row.get(6),
            is_admin: row.get(7),
        })
    }

    /// `PATCH /v1/users/me {display_name?, handle?}` (spec D14): changes the display name,
    /// the handle or both, at least one, in one transaction. A handle any other account
    /// holds is `handle_taken` (the unique constraint decides); the old handle is free at
    /// once. Nothing else stores handles, so nothing else changes. The owner of a session hears
    /// once that the session has another name.
    pub async fn update_profile(
        &self,
        caller: Caller,
        display_name: Option<&str>,
        handle: Option<&str>,
    ) -> Result<OwnProfile, AuthError> {
        let display_name = display_name.map(rules::display_name).transpose()?;
        let handle = handle.map(rules::handle).transpose()?;
        if display_name.is_none() && handle.is_none() {
            return Err(AuthError::Invalid(Invalid {
                field: "body",
                reason: "give display_name, handle or both",
            }));
        }
        crate::agents::expire(&self.pool).await?;
        let mut tx = self.pool.begin().await?;
        self.lock_enabled_account(&mut tx, caller.user_id).await?;
        let has_new_name = match &display_name {
            Some(display_name) => set_name(&mut tx, caller.user_id, display_name).await?,
            None => false,
        };
        let renamed = match &handle {
            Some(handle) => set_handle(&mut tx, caller.user_id, handle).await?,
            None => false,
        };
        if has_new_name || renamed {
            tell_of_new_name(&mut tx, caller.user_id).await?;
        }
        tx.commit().await?;
        if renamed {
            tracing::info!(
                target: "security",
                event = "auth.handle.changed",
                user_id = %caller.user_id,
                "a user changed their handle"
            );
        }
        self.own_profile(caller).await
    }

    /// `PATCH /v1/users/me {display_name}`.
    pub async fn set_display_name(
        &self,
        caller: Caller,
        display_name: &str,
    ) -> Result<OwnProfile, AuthError> {
        self.update_profile(caller, Some(display_name), None).await
    }

    /// `GET /v1/users/lookup?handle=…`: the verified user with this handle (with or
    /// without the `@`, in any case). Unverified accounts are not users yet.
    pub async fn lookup(&self, handle: &str) -> Result<PublicProfile, AuthError> {
        let handle = rules::handle(handle)?;
        let row = sqlx::query(&format!(
            "SELECT account.user_id, account.handle::text, account.display_name, account.kind, \
             account.owner_user_id, owner.display_name, owner.handle::text \
             FROM auth.user_account AS account {OWNER_JOIN} \
             WHERE account.handle = $1::citext AND account.email_verified_at IS NOT NULL \
             AND account.disabled_at IS NULL"
        ))
        .bind(&handle)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthError::UserNotFound)?;
        Ok(PublicProfile {
            user_id: row.get(0),
            handle: row.get(1),
            display_name: row.get(2),
            kind: row.get(3),
            owner_user_id: row.get(4),
            owner_display_name: row.get(5),
            owner_handle: row.get(6),
            deleted: false,
        })
    }

    /// The profiles of the verified users among `users`, sorted by user id: a deleted
    /// (disabled) account as a tombstone ([`PublicProfile::tombstone`]). The caller checks
    /// first that they may be shown (`GET /v1/users?ids=…` asks message-svc), so a
    /// tombstone only reaches someone with a contact, a request or a conversation. It names
    /// nobody, also to someone who sent a request after the deletion.
    pub async fn profiles(&self, users: &[Uuid]) -> Result<Vec<PublicProfile>, AuthError> {
        let rows = sqlx::query(&format!(
            "SELECT account.user_id, account.handle::text, account.display_name, account.kind, \
             account.owner_user_id, account.disabled_at IS NOT NULL, owner.display_name, \
             owner.handle::text FROM auth.user_account AS account {OWNER_JOIN} \
             WHERE account.user_id = ANY($1) AND account.email_verified_at IS NOT NULL \
             ORDER BY account.user_id"
        ))
        .bind(users)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|row| {
                if row.get::<bool, _>(5) {
                    return PublicProfile::tombstone(row.get(0), row.get(3));
                }
                PublicProfile {
                    user_id: row.get(0),
                    handle: row.get(1),
                    display_name: row.get(2),
                    kind: row.get(3),
                    owner_user_id: row.get(4),
                    owner_display_name: row.get(6),
                    owner_handle: row.get(7),
                    deleted: false,
                }
            })
            .collect())
    }
}
