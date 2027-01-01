//! The log of received bytes (`messaging.attachment_uploads`, migration 0048), which the upload
//! limits of a user are counted from.

use chrono::{DateTime, Utc};
use push_domain::attachments::QUOTA_DAY;
use push_domain::{AttachmentKind, ChunkRetries, DomainResult, UploadSessionId, UserId};
use sqlx::PgConnection;

use crate::attachments::convert;
use crate::error::store_error;

/// What a row of the log is.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Entry {
    /// An upload, or the opening of a session.
    Upload(AttachmentKind),
    /// The bytes of a stored chunk, whose session counted already.
    Chunk,
    /// The bytes of a chunk of this session that did not arrive whole.
    Try(UploadSessionId),
}

pub(crate) async fn note(
    conn: &mut PgConnection,
    user: UserId,
    entry: Entry,
    bytes: u64,
    now: DateTime<Utc>,
) -> DomainResult<()> {
    let (kind, retry_of) = match entry {
        Entry::Upload(kind) => (kind, None),
        Entry::Chunk => (AttachmentKind::File, None),
        Entry::Try(session) => (AttachmentKind::File, Some(session.0)),
    };
    sqlx::query(
        "INSERT INTO messaging.attachment_uploads \
         (user_id, at, bytes, kind, counts_as_upload, retry_of) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(user.0)
    .bind(now)
    .bind(convert::<i64, u64>(bytes, "received bytes")?)
    .bind(kind.code())
    .bind(matches!(entry, Entry::Upload(_)))
    .bind(retry_of)
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

/// File bytes received in the last 24 hours: deleting a file keeps them.
pub(crate) async fn file_bytes(
    conn: &mut PgConnection,
    user: UserId,
    now: DateTime<Utc>,
) -> DomainResult<u64> {
    let received: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(bytes), 0)::bigint FROM messaging.attachment_uploads \
         WHERE user_id = $1 AND kind = $2 AND at > $3",
    )
    .bind(user.0)
    .bind(AttachmentKind::File.code())
    .bind(now - QUOTA_DAY)
    .fetch_one(conn)
    .await
    .map_err(store_error)?;
    Ok(received.unsigned_abs())
}

/// The bytes of the chunk of `session` that did not arrive whole yet.
pub(crate) async fn tries(
    conn: &mut PgConnection,
    user: UserId,
    session: UploadSessionId,
    now: DateTime<Utc>,
) -> DomainResult<u64> {
    let tried: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(bytes), 0)::bigint FROM messaging.attachment_uploads \
         WHERE user_id = $1 AND retry_of = $2 AND at > $3",
    )
    .bind(user.0)
    .bind(session.0)
    .bind(now - QUOTA_DAY)
    .fetch_one(conn)
    .await
    .map_err(store_error)?;
    Ok(tried.unsigned_abs())
}

/// Notes the `size` bytes of a stored chunk of `session`. Its earlier tries count no more, but
/// for what is over the tries that `retries` forgives.
pub(crate) async fn note_chunk(
    conn: &mut PgConnection,
    (user, session): (UserId, UploadSessionId),
    size: u64,
    retries: ChunkRetries,
    now: DateTime<Utc>,
) -> DomainResult<()> {
    let tried = tries(&mut *conn, user, session, now).await?;
    sqlx::query("DELETE FROM messaging.attachment_uploads WHERE user_id = $1 AND retry_of = $2")
        .bind(user.0)
        .bind(session.0)
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    let counted = size + (tried - retries.forgiven(tried, size));
    note(conn, user, Entry::Chunk, counted, now).await
}
