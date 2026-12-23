//! `GET /v1/calls/ice-servers` and the account whose relay quota a caller uses
//! (docs/calls.md, "TURN").

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use chrono::SecondsFormat;
use serde_json::json;
use uuid::Uuid;

use crate::api::{Api, ClientIp, caller};
use crate::error::AuthError;
use crate::limits::Action;
use crate::service::Auth;

/// `GET /v1/calls/ice-servers` (spec 2026-11-03 voice calls §8): the caller's ICE servers
/// for `RTCPeerConnection`, `{"ice_servers": [{urls, username?, credential?}],
/// "expires_at", "relay"}`; `turn_unavailable` (503) instead of servers that could not
/// work. Credentials count against a person, also an agent's, and are never logged.
pub(crate) async fn ice_servers(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let user = caller.user_id.to_string();
    api.limits
        .check(Action::TURN_CREDENTIALS, ip, Some(&user))
        .await?;
    let Some(account) = api.auth.relay_account(caller.user_id).await? else {
        return Err(api.turn.refuse());
    };
    let servers = api.turn.ice_servers(account).await?;
    Ok(Json(json!({
        "ice_servers": servers.servers,
        "expires_at": servers.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "relay": servers.relay,
    }))
    .into_response())
}

impl Auth {
    /// The account that the relay logins of `user_id` count against: the owner of an agent,
    /// else the person. coturn's quota counts this id, so a person gets no more of the relay
    /// through agents. `None` for the agent of a disabled owner: the agent keeps
    /// its sign-in, and must not keep a relay for a person who was shut out.
    pub(crate) async fn relay_account(&self, user_id: Uuid) -> Result<Option<Uuid>, AuthError> {
        let account = sqlx::query_scalar(
            "SELECT payer.user_id FROM auth.user_account AS account \
             JOIN auth.user_account AS payer \
             ON payer.user_id = coalesce(account.owner_user_id, account.user_id) \
             WHERE account.user_id = $1 AND payer.disabled_at IS NULL",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(account)
    }
}
