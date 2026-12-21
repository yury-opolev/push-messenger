use chrono::{DateTime, Utc};
use push_domain::{ConversationId, DomainError, DomainResult, UserId};
use sqlx::PgConnection;

use crate::error::store_error;

pub(crate) async fn set_hidden(
    connection: &mut PgConnection,
    conversation: ConversationId,
    user: UserId,
    hidden: bool,
    at: DateTime<Utc>,
) -> DomainResult<bool> {
    let changed = sqlx::query(
        "INSERT INTO messaging.conversation_view (conversation_id, user_id, hidden, changed_at) \
         SELECT $1, $2, $3, $4 WHERE $3 \
         ON CONFLICT (conversation_id, user_id) DO UPDATE \
         SET hidden = EXCLUDED.hidden, changed_at = EXCLUDED.changed_at \
         WHERE conversation_view.hidden <> EXCLUDED.hidden",
    )
    .bind(conversation.0)
    .bind(user.0)
    .bind(hidden)
    .bind(at)
    .execute(&mut *connection)
    .await
    .map_err(store_error)?
    .rows_affected();
    if changed > 0 {
        return Ok(true);
    }
    if hidden {
        return Ok(false);
    }
    show(connection, conversation, user, at).await
}

async fn show(
    connection: &mut PgConnection,
    conversation: ConversationId,
    user: UserId,
    at: DateTime<Utc>,
) -> DomainResult<bool> {
    let changed = sqlx::query(
        "UPDATE messaging.conversation_view SET hidden = false, changed_at = $3 \
         WHERE conversation_id = $1 AND user_id = $2 AND hidden",
    )
    .bind(conversation.0)
    .bind(user.0)
    .bind(at)
    .execute(&mut *connection)
    .await
    .map_err(store_error)?
    .rows_affected();
    if changed > 0 {
        return Ok(true);
    }
    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM messaging.conversation_member \
         WHERE conversation_id = $1 AND user_id = $2)",
    )
    .bind(conversation.0)
    .bind(user.0)
    .fetch_one(connection)
    .await
    .map_err(store_error)?;
    if !member {
        return Err(DomainError::Store(
            "foreign key violation: member does not exist".to_owned(),
        ));
    }
    Ok(false)
}
