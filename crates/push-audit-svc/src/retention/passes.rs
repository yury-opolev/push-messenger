//! How the last retention pass ended, in `messaging.audit_retention_pass`. It is in the database, so
//! it outlives a restart and any process can show it.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgConnection;

const LAST: &str = "SELECT last_complete_at, last_failed FROM messaging.audit_retention_pass";
const NOTE: &str = "INSERT INTO messaging.audit_retention_pass (last_complete_at, last_failed) \
    VALUES ($1, $1 IS NULL) ON CONFLICT (is_only) DO UPDATE \
    SET last_complete_at = coalesce($1, audit_retention_pass.last_complete_at), \
        last_failed = excluded.last_failed";

/// How the last retention pass ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PassState {
    /// When the last pass that did all its steps began, or `None` before the first.
    pub last_complete_at: Option<DateTime<Utc>>,
    /// Whether a step of the last pass failed.
    pub last_failed: bool,
}

/// Writes down that a pass did all its steps, with the time it began, or that it failed.
pub async fn note(
    connection: &mut PgConnection,
    complete: Option<DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    let note = sqlx::query(NOTE).bind(complete);
    note.execute(connection).await.map(drop)
}

/// How the last pass ended. Before the first, nothing failed.
pub async fn last(connection: &mut PgConnection) -> Result<PassState, sqlx::Error> {
    let row: Option<(Option<DateTime<Utc>>, bool)> =
        sqlx::query_as(LAST).fetch_optional(connection).await?;
    let (last_complete_at, last_failed) = row.unwrap_or_default();
    Ok(PassState {
        last_complete_at,
        last_failed,
    })
}
