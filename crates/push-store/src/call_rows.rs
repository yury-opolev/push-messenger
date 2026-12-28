//! How a call is written in `messaging.call_history`.

use push_domain::UserId;
use push_domain::calls::{CallDirection, CallHistoryRow, EndReason, MediaKind};
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::rows::decode_error;

const DIRECTIONS: [CallDirection; 2] = [CallDirection::In, CallDirection::Out];
const MEDIA: [MediaKind; 2] = [MediaKind::Audio, MediaKind::Video];
const OUTCOMES: [EndReason; 7] = [
    EndReason::Completed,
    EndReason::Missed,
    EndReason::Declined,
    EndReason::Cancelled,
    EndReason::Busy,
    EndReason::Failed,
    EndReason::Unreachable,
];

/// A call direction as the `direction` column stores it.
pub(crate) fn direction(direction: CallDirection) -> &'static str {
    match direction {
        CallDirection::In => "in",
        CallDirection::Out => "out",
    }
}

/// The one of `all` whose `name` is in `column`.
fn known<T: Copy>(
    row: &PgRow,
    column: &str,
    all: &[T],
    name: fn(T) -> &'static str,
) -> Result<T, sqlx::Error> {
    let stored: String = row.try_get(column)?;
    let found = all.iter().copied().find(|one| name(*one) == stored);
    found.ok_or_else(|| decode_error(format!("unknown call_history.{column} {stored:?}")))
}

/// One row of `messaging.call_history`.
pub(crate) fn call_history_row(row: &PgRow) -> Result<CallHistoryRow, sqlx::Error> {
    let seconds: i32 = row.try_get("duration_s")?;
    let duration_s = u32::try_from(seconds);
    Ok(CallHistoryRow {
        call_id: row.try_get("call_id")?,
        user: UserId(row.try_get("user_id")?),
        peer: UserId(row.try_get("peer_user_id")?),
        direction: known(row, "direction", &DIRECTIONS, direction)?,
        started_at: row.try_get("started_at")?,
        answered_at: row.try_get("answered_at")?,
        ended_at: row.try_get("ended_at")?,
        duration_s: duration_s.map_err(|_| decode_error("a negative duration".to_owned()))?,
        outcome: known(row, "outcome", &OUTCOMES, EndReason::as_str)?,
        started_by_agent: row.try_get("started_by_agent")?,
        media: known(row, "media", &MEDIA, MediaKind::as_str)?,
    })
}
