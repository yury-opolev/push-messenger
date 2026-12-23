//! The owner's inbound policies of an agent: `/v1/agents/{agent_id}/inbound-policy` (whose
//! messages reach the backend) and `/files-policy` (whose files do). Both take the values
//! of [`INBOUND_POLICIES`] and answer `{"policy": "owner_only"}`.

use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use push_proto::internal::v1::SetInboundRequest;
use push_proto::internal::v1::agent_owners_client::AgentOwnersClient;
use push_proto::v1::InboundPolicy;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::api::{Api, ClientIp, JsonBody};
use crate::audit::OwnerAudit;
use crate::directory::MessageSvc;
use crate::error::AuthError;
use crate::owners::{
    AgentSettings, INBOUND_POLICIES, finish, known, malformed, of, owner_of, refused, settings_of,
};
use crate::rules::Invalid;

/// Which of an agent's inbound policies a route reads or sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inbound {
    /// Whose messages reach the backend.
    Backend,
    /// Whose files reach the backend.
    Files,
}

impl Inbound {
    fn of(self, settings: &AgentSettings) -> &'static str {
        match self {
            Self::Backend => settings.inbound,
            Self::Files => settings.files,
        }
    }
}

pub(crate) fn inbound_name(policy: InboundPolicy) -> Result<&'static str, AuthError> {
    Ok(match policy {
        InboundPolicy::OwnerOnly => "owner_only",
        InboundPolicy::OwnerAgents => "owner_agents",
        InboundPolicy::Contacts => "contacts",
        InboundPolicy::Unspecified => return Err(malformed("an inbound policy")),
    })
}

/// The files policy of a server that sends none is the owner only.
pub(crate) fn files_name(policy: InboundPolicy) -> Result<&'static str, AuthError> {
    match policy {
        InboundPolicy::Unspecified => Ok("owner_only"),
        policy => inbound_name(policy),
    }
}

fn inbound_code(name: &str) -> Option<InboundPolicy> {
    Some(match name {
        "owner_only" => InboundPolicy::OwnerOnly,
        "owner_agents" => InboundPolicy::OwnerAgents,
        "contacts" => InboundPolicy::Contacts,
        _ => return None,
    })
}

/// Sets `which` of the agent's inbound policies at message-svc; the settings now.
pub(crate) async fn set(
    client: &AgentOwnersClient<MessageSvc>,
    (owner, agent): (Uuid, Uuid),
    which: Inbound,
    policy: &'static str,
) -> Result<AgentSettings, AuthError> {
    let code = inbound_code(policy).ok_or(AuthError::Invalid(Invalid {
        field: "policy",
        reason: "expected owner_only, owner_agents or contacts",
    }))?;
    let request = SetInboundRequest {
        agent: Some(of(owner, agent)),
        policy: code.into(),
    };
    let mut client = client.clone();
    let reply = match which {
        Inbound::Backend => client.set_inbound(request).await,
        Inbound::Files => client.set_files(request).await,
    };
    let rpc = if which == Inbound::Files {
        "SetFiles"
    } else {
        "SetInbound"
    };
    settings_of(reply.map_err(|status| refused(rpc, &status))?.into_inner())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InboundBody {
    policy: String,
}

async fn read(
    api: Api,
    headers: HeaderMap,
    ip: Option<std::net::IpAddr>,
    agent_id: String,
    which: Inbound,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        let (owner, agent) = owner_of(&api, &headers, ip, &agent_id, &mut audit).await?;
        let policy = which.of(&api.agent_owners.settings(owner, agent).await?);
        audit.policy = Some(policy);
        Ok(Json(json!({ "policy": policy })).into_response())
    }
    .await;
    finish(result, audit)
}

async fn write(
    api: Api,
    headers: HeaderMap,
    ip: Option<std::net::IpAddr>,
    agent_id: String,
    (which, body): (Inbound, Result<JsonBody<InboundBody>, AuthError>),
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        let (owner, agent) = owner_of(&api, &headers, ip, &agent_id, &mut audit).await?;
        let JsonBody(body) = body?;
        let policy = known(&INBOUND_POLICIES, &body.policy).ok_or(AuthError::Invalid(Invalid {
            field: "policy",
            reason: "expected owner_only, owner_agents or contacts",
        }))?;
        let settings = api
            .agent_owners
            .set_inbound(owner, agent, which, policy)
            .await?;
        let policy = which.of(&settings);
        audit.policy = Some(policy);
        Ok(Json(json!({ "policy": policy })).into_response())
    }
    .await;
    finish(result, audit)
}

type Body = Result<JsonBody<InboundBody>, AuthError>;

fn get_of(which: Inbound) -> axum::routing::MethodRouter<Api> {
    get(
        move |State(api): State<Api>,
              headers: HeaderMap,
              ClientIp(ip): ClientIp,
              Path(agent): Path<String>| async move {
            read(api, headers, ip, agent, which).await
        },
    )
}

fn put_of(
    which: Inbound,
    router: axum::routing::MethodRouter<Api>,
) -> axum::routing::MethodRouter<Api> {
    router.put(
        move |State(api): State<Api>,
              headers: HeaderMap,
              ClientIp(ip): ClientIp,
              Path(agent): Path<String>,
              body: Body| async move { write(api, headers, ip, agent, (which, body)).await },
    )
}

/// `inbound-policy` and `files-policy`, each read with GET and set with PUT.
pub(crate) fn routes() -> Router<Api> {
    let (backend, files) = (Inbound::Backend, Inbound::Files);
    Router::new()
        .route(
            "/v1/agents/{agent_id}/inbound-policy",
            put_of(backend, get_of(backend)),
        )
        .route(
            "/v1/agents/{agent_id}/files-policy",
            put_of(files, get_of(files)),
        )
}
