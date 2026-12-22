//! The owner's stops of an agent's chat (spec 2026-12-21 extras §5.5): `GET
//! /v1/agents/{agent_id}/stops` and `PUT` or `DELETE /v1/agents/{agent_id}/stops/{user_id}`.
//! The checks are those of the other owner routes ([`crate::owners`]): everyone but the
//! owner gets `not_found`. message-svc holds the stops and checks the ownership again.

use async_trait::async_trait;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use push_proto::internal::v1::{AgentPeerRequest, AgentRef};
use serde_json::json;
use uuid::Uuid;

use crate::api::{Api, ClientIp};
use crate::audit::OwnerAudit;
use crate::error::AuthError;
use crate::owners::{
    GrpcAgentOwners, NoAgentOwners, finish, of, owner_of, path_user, refused, user,
};

/// message-svc's calls that stop an agent's chat with somebody and allow it again. Every
/// method is for `owner`'s `agent`; message-svc answers `NotFound` for any other pair.
/// Without message-svc every method answers `Unavailable`.
#[async_trait]
pub trait AgentStopApi: Send + Sync {
    /// Stops the agent's chat with `peer`. Idempotent. The owner as `peer` is
    /// `OwnerContact`; an unknown user stores nothing.
    async fn stop(&self, _owner: Uuid, _agent: Uuid, _peer: Uuid) -> Result<(), AuthError> {
        Err(AuthError::Unavailable)
    }

    /// Lifts the stop. Idempotent; the errors are those of [`Self::stop`].
    async fn allow(&self, _owner: Uuid, _agent: Uuid, _peer: Uuid) -> Result<(), AuthError> {
        Err(AuthError::Unavailable)
    }

    /// The peers the owner stopped the agent's chat with, sorted.
    async fn stops(&self, _owner: Uuid, _agent: Uuid) -> Result<Vec<Uuid>, AuthError> {
        Err(AuthError::Unavailable)
    }
}

#[async_trait]
impl AgentStopApi for NoAgentOwners {}

fn peer_of(owner: Uuid, agent: Uuid, peer: Uuid) -> AgentPeerRequest {
    AgentPeerRequest {
        agent: Some(of(owner, agent)),
        user_id: push_proto::id_bytes(peer),
    }
}

#[async_trait]
impl AgentStopApi for GrpcAgentOwners {
    async fn stop(&self, owner: Uuid, agent: Uuid, peer: Uuid) -> Result<(), AuthError> {
        let request = peer_of(owner, agent, peer);
        let done = self.client.clone().stop_peer(request).await;
        done.map_err(|status| refused("StopPeer", &status))?;
        Ok(())
    }

    async fn allow(&self, owner: Uuid, agent: Uuid, peer: Uuid) -> Result<(), AuthError> {
        let request = peer_of(owner, agent, peer);
        let done = self.client.clone().allow_peer(request).await;
        done.map_err(|status| refused("AllowPeer", &status))?;
        Ok(())
    }

    async fn stops(&self, owner: Uuid, agent: Uuid) -> Result<Vec<Uuid>, AuthError> {
        let reference: AgentRef = of(owner, agent);
        let reply = self.client.clone().list_stops(reference).await;
        let reply = reply.map_err(|status| refused("ListStops", &status))?;
        reply
            .into_inner()
            .user_ids
            .iter()
            .map(|bytes| user(bytes))
            .collect()
    }
}

/// `GET /v1/agents/{agent_id}/stops`: `{"stopped": ["<user id>", …]}`.
pub(crate) async fn list_stops(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Path(agent_id): Path<String>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        let (owner, agent) = owner_of(&api, &headers, ip, &agent_id, &mut audit).await?;
        let stopped = api.agent_owners.stops(owner, agent).await?;
        audit.count = Some(stopped.len());
        Ok(Json(json!({ "stopped": stopped })).into_response())
    }
    .await;
    finish(result, audit)
}

/// `PUT /v1/agents/{agent_id}/stops/{user_id}`: 204, also when the chat was stopped
/// already; the owner is `400 owner_contact`.
pub(crate) async fn stop_peer(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Path((agent_id, user_id)): Path<(String, String)>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        let (owner, agent) = owner_of(&api, &headers, ip, &agent_id, &mut audit).await?;
        let peer = path_user(&user_id)?;
        audit.peer = Some(peer);
        api.agent_owners.stop(owner, agent, peer).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    finish(result, audit)
}

/// `DELETE /v1/agents/{agent_id}/stops/{user_id}`: 204, also when nothing was stopped;
/// the owner is `400 owner_contact`.
pub(crate) async fn allow_peer(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Path((agent_id, user_id)): Path<(String, String)>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        let (owner, agent) = owner_of(&api, &headers, ip, &agent_id, &mut audit).await?;
        let peer = path_user(&user_id)?;
        audit.peer = Some(peer);
        api.agent_owners.allow(owner, agent, peer).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    finish(result, audit)
}
