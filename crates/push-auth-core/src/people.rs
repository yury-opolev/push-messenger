//! The admin flag of a person (spec 2026-12-18 invitations and admins, 7.4): who may use
//! the admin routes on the public listener. Only the operator changes it.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::agents::HUMAN_ACCOUNT;
use crate::error::AuthError;
use crate::rules::Invalid;
use crate::service::Auth;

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

impl Auth {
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
    /// cannot be an admin; for an agent the check constraint backs this up.
    pub async fn set_admin_flag(
        &self,
        user_id: Uuid,
        is_admin: bool,
    ) -> Result<(AdminFlag, bool), AuthError> {
        let mut transaction = self.pool.begin().await?;
        let row = sqlx::query(&format!(
            "SELECT a.handle::text, a.is_admin, {HUMAN_ACCOUNT} FROM auth.user_account a \
             WHERE a.user_id = $1 FOR UPDATE"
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
}
