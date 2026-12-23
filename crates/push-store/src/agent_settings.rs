//! An agent's settings, in `messaging.agent_settings`.

use chrono::{DateTime, Utc};
use push_domain::{
    AgentSettings, DomainError, DomainResult, InboundPolicy, OutgoingPolicy, UserId,
};
use sqlx::PgConnection;

use crate::error::store_error;

type Row = (i16, i16, i16, i16, i16, i16);

fn outgoing(code: i16) -> DomainResult<OutgoingPolicy> {
    OutgoingPolicy::from_code(code)
        .ok_or_else(|| DomainError::Store(format!("unknown outgoing policy {code}")))
}

fn inbound(code: i16) -> DomainResult<InboundPolicy> {
    InboundPolicy::from_code(code)
        .ok_or_else(|| DomainError::Store(format!("unknown inbound policy {code}")))
}

/// The settings of `agent`; the defaults when none were stored.
pub(crate) async fn read(conn: &mut PgConnection, agent: UserId) -> DomainResult<AgentSettings> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT inbound, requests, chats, groups, calls, files FROM messaging.agent_settings \
         WHERE agent_user_id = $1",
    )
    .bind(agent.0)
    .fetch_optional(conn)
    .await
    .map_err(store_error)?;
    let Some((inbound_code, requests, chats, groups, calls, files)) = row else {
        return Ok(AgentSettings::default());
    };
    Ok(AgentSettings {
        inbound: inbound(inbound_code)?,
        requests: outgoing(requests)?,
        chats: outgoing(chats)?,
        groups: outgoing(groups)?,
        calls: outgoing(calls)?,
        files: inbound(files)?,
    })
}

/// Stores `settings` for `agent`, replacing what was there.
pub(crate) async fn write(
    conn: &mut PgConnection,
    agent: UserId,
    settings: &AgentSettings,
    at: DateTime<Utc>,
) -> DomainResult<()> {
    sqlx::query(
        "INSERT INTO messaging.agent_settings \
         (agent_user_id, inbound, requests, chats, groups, calls, files, changed_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (agent_user_id) \
         DO UPDATE SET inbound = excluded.inbound, requests = excluded.requests, \
            chats = excluded.chats, groups = excluded.groups, calls = excluded.calls, \
            files = excluded.files, changed_at = excluded.changed_at",
    )
    .bind(agent.0)
    .bind(settings.inbound.code())
    .bind(settings.requests.code())
    .bind(settings.chats.code())
    .bind(settings.groups.code())
    .bind(settings.calls.code())
    .bind(settings.files.code())
    .bind(at)
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(())
}
