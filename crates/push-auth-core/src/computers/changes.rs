//! Telling others what happened to a computer: the audit trail, and the owner when it is new.

use chrono::Utc;
use sqlx::PgConnection;
use uuid::Uuid;

use super::life::{lock_owner, tell_owner};
use crate::Auth;
use crate::devices::Caller;
use crate::error::AuthError;
use crate::outbox::{self, ComputerChange, ConnectedBy, Email, Event};

/// A computer as a change left it.
pub(super) struct Changed<'a> {
    pub computer: Uuid,
    pub owner: Uuid,
    pub key: &'a str,
    pub name: &'a str,
}

/// Reports `change`, once this commits. The owner's devices read their computers again.
pub(super) async fn report(
    connection: &mut PgConnection,
    changed: &Changed<'_>,
    change: ComputerChange,
) -> Result<(), AuthError> {
    let event = Event::ComputerChanged {
        user_id: changed.owner,
        computer_id: changed.computer,
        key_thumbprint: changed.key.to_owned(),
        name: changed.name.to_owned(),
        change,
        changed_at: Utc::now(),
    };
    outbox::write(connection, &event).await?;
    tell_owner(connection, changed.owner).await
}

/// Sends an email about a new computer, if the owner has an address.
pub(super) async fn send_notice(
    connection: &mut PgConnection,
    (owner, name): (Uuid, &str),
    by: ConnectedBy,
) -> Result<(), AuthError> {
    let address: Option<String> =
        sqlx::query_scalar("SELECT email::text FROM auth.user_account WHERE user_id = $1")
            .bind(owner)
            .fetch_one(&mut *connection)
            .await?;
    if let Some(to) = address {
        let email = Email::ComputerConnected {
            name: name.to_owned(),
            by,
        };
        let event = Event::EmailSend {
            user_id: owner,
            to,
            email,
        };
        outbox::write(connection, &event).await?;
    }
    Ok(())
}

impl Auth {
    /// The owner has seen a new computer. It is safe to repeat.
    pub(crate) async fn see_computer(
        &self,
        owner: Caller,
        computer: Uuid,
    ) -> Result<(), AuthError> {
        self.computer_settings()?;
        let mut tx = self.pool.begin().await?;
        lock_owner(&mut tx, owner.user_id).await?;
        let was_new: Option<bool> = sqlx::query_scalar(
            "SELECT is_new FROM auth.computer WHERE computer_id = $1 AND owner_user_id = $2 \
             AND (ended_reason IS DISTINCT FROM 'disconnected' OR is_new)",
        )
        .bind(computer)
        .bind(owner.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if was_new.ok_or(AuthError::NotFound)? {
            sqlx::query("UPDATE auth.computer SET is_new = false WHERE computer_id = $1")
                .bind(computer)
                .execute(&mut *tx)
                .await?;
            tell_owner(&mut tx, owner.user_id).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
