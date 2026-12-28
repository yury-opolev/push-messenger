//! How a call is written in `messaging.call_history`.

use push_domain::UserId;
use push_domain::calls::{CallDirection, CallHistoryRow, EndReason, MediaKind};
use sqlx::Row;
use sqlx::postgres::PgRow;

pub(crate) fn direction(direction: CallDirection) -> &'static str {
    match direction {
        CallDirection::In => "in",
        CallDirection::Out => "out",
    }
}

/// One row of `messaging.call_history`.
pub(crate) fn call_history_row(row: &PgRow) -> Result<CallHistoryRow, sqlx::Error> {
    let decode_error = |column: &str, value: &str| sqlx::Error::ColumnDecode {
        index: column.to_owned(),
        source: format!("unknown value {value:?}").into(),
    };
    let direction: String = row.try_get("direction")?;
    let direction = match direction.as_str() {
        "in" => CallDirection::In,
        "out" => CallDirection::Out,
        other => return Err(decode_error("direction", other)),
    };
    let outcome: String = row.try_get("outcome")?;
    let outcome = [
        EndReason::Completed,
        EndReason::Missed,
        EndReason::Declined,
        EndReason::Cancelled,
        EndReason::Busy,
        EndReason::Failed,
        EndReason::Unreachable,
    ]
    .into_iter()
    .find(|reason| reason.as_str() == outcome)
    .ok_or_else(|| decode_error("outcome", &outcome))?;
    let media: String = row.try_get("media")?;
    let media = [MediaKind::Audio, MediaKind::Video]
        .into_iter()
        .find(|kind| kind.as_str() == media)
        .ok_or_else(|| decode_error("media", &media))?;
    let duration_s: i32 = row.try_get("duration_s")?;
    Ok(CallHistoryRow {
        call_id: row.try_get("call_id")?,
        user: UserId(row.try_get("user_id")?),
        peer: UserId(row.try_get("peer_user_id")?),
        direction,
        started_at: row.try_get("started_at")?,
        answered_at: row.try_get("answered_at")?,
        ended_at: row.try_get("ended_at")?,
        duration_s: u32::try_from(duration_s).map_err(|_| sqlx::Error::ColumnDecode {
            index: "duration_s".to_owned(),
            source: "negative".into(),
        })?,
        outcome,
        started_by_agent: row.try_get("started_by_agent")?,
        media,
    })
}
