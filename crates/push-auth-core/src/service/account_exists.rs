//! The email a signup sends when the address already has a verified account.

use sqlx::{PgConnection, Row};

use crate::error::AuthError;
use crate::outbox::{Email, Event};

/// The "account exists" email to the owner of `email`, which must have an account.
pub(super) async fn account_exists(
    connection: &mut PgConnection,
    email: &str,
) -> Result<Event, AuthError> {
    let existing = sqlx::query(
        "SELECT user_id, email::text, handle::text \
         FROM auth.user_account WHERE email = $1::citext",
    )
    .bind(email)
    .fetch_one(connection)
    .await?;
    Ok(Event::EmailSend {
        user_id: existing.get(0),
        to: existing.get(1),
        email: Email::AccountExists {
            handle: existing.get(2),
        },
    })
}
