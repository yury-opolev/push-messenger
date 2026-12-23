//! The admin routes of the public listener (spec 2026-12-18 invitations and admins, 7.5 and
//! 7.6): the gate every one of them starts with, the invitation routes and the list of
//! every agent. They share the `/v1/admin` prefix with the operator API but no path, and
//! the chart's Ingress names only the two prefixes below.

use std::net::IpAddr;

use axum::Json;
use axum::Router;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent_view::{self, AttachmentPath, CallsQuery, HistoryQuery, ViewedAgent, page_limit};
use crate::api::{Api, ClientIp, caller};
use crate::audit::OwnerAudit;
use crate::error::AuthError;
use crate::invitation_routes;
use crate::limits::Action;
use crate::owners::{finish, path_user};
use crate::rules::Invalid;

const INVITATIONS_PATH: &str = "/v1/admin/invitations";
const REVOKE_PATH: &str = "/v1/admin/invitations/{invitation_id}/revoke";
const AGENTS_PATH: &str = "/v1/admin/agents";
const AGENT_PATH: &str = "/v1/admin/agents/{agent_id}";
const CONVERSATIONS_PATH: &str = "/v1/admin/agents/{agent_id}/conversations";
const MESSAGES_PATH: &str = "/v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages";
const ATTACHMENT_LINK_PATH: &str = "/v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link";
const CALLS_PATH: &str = "/v1/admin/agents/{agent_id}/calls";

/// Every path of the admin routes on the public listener. The routers are built from the
/// constants above; this table is for the test that compares it with the operator
/// listener's paths, which must share none. That test compares two lists: it cannot notice
/// a route that is missing from this table. Add each new route here too.
#[cfg(test)]
pub(crate) const PUBLIC_ADMIN_PATHS: &[&str] = &[
    INVITATIONS_PATH,
    REVOKE_PATH,
    AGENTS_PATH,
    AGENT_PATH,
    CONVERSATIONS_PATH,
    MESSAGES_PATH,
    ATTACHMENT_LINK_PATH,
    CALLS_PATH,
];

/// The admin routes of the public API.
pub(crate) fn admin_routes() -> Router<Api> {
    Router::new()
        .route(
            INVITATIONS_PATH,
            post(invitation_routes::create).get(invitation_routes::list),
        )
        .route(REVOKE_PATH, post(invitation_routes::revoke))
        .route(AGENTS_PATH, get(list_agents))
        .route(AGENT_PATH, delete(delete_agent))
        .route(CONVERSATIONS_PATH, get(conversations))
        .route(MESSAGES_PATH, get(messages))
        .route(ATTACHMENT_LINK_PATH, get(attachment_link))
        .route(CALLS_PATH, get(calls))
}

/// The admin of an admin route, after the token, the rate limit for `action` (keyed by the
/// caller) and the admin check. A bad token is 401, as everywhere; everything else that is
/// not an admin is `NotFound`, so a non-admin cannot tell an admin route from a missing
/// one. Fills `audit` as it learns: the caller is in `owner`.
pub(crate) async fn admin_of(
    api: &Api,
    headers: &HeaderMap,
    ip: Option<IpAddr>,
    action: Action,
    audit: &mut OwnerAudit,
) -> Result<Uuid, AuthError> {
    let caller = caller(api, headers).await?;
    audit.owner = Some(caller.user_id);
    api.limits
        .check(action, ip, Some(&caller.user_id.to_string()))
        .await?;
    if !api.auth.is_active_admin(caller.user_id).await? {
        return Err(AuthError::NotFound);
    }
    audit.admitted = true;
    Ok(caller.user_id)
}

#[derive(Deserialize)]
pub(crate) struct AgentsQuery {
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

/// `GET /v1/admin/agents?after=&limit=`: `{agents: [...], next?}`, enrolled and enabled
/// agents in id order; `next` is the last id when the page is full.
pub(crate) async fn list_agents(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    query: Result<Query<AgentsQuery>, QueryRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        admin_of(&api, &headers, ip, Action::AGENT_OWNER, &mut audit).await?;
        let Ok(Query(query)) = query else {
            return Err(AuthError::Invalid(Invalid {
                field: "query",
                reason: "expected after and limit only once each",
            }));
        };
        let limit = page_limit(query.limit.as_deref())?;
        let after = query.after.as_deref().map(read_after).transpose()?;
        let agents = api.auth.agents_page(after, limit).await?;
        audit.count = Some(agents.len());
        let mut answer =
            json!({ "agents": agents.iter().map(|agent| agent.to_json()).collect::<Vec<Value>>() });
        if agents.len() == limit as usize
            && let Some(last) = agents.last()
        {
            answer["next"] = json!(last.user_id);
        }
        Ok(Json(answer).into_response())
    }
    .await;
    finish(result, audit)
}

/// `DELETE /v1/admin/agents/{agent_id}`: 204 with no body, after what the owner's own delete
/// does (see `Auth::delete_enrolled_agent`). A bad id, and an agent that is pending,
/// deleted or unknown, or a person, are all the `NotFound` of a missing path, after the
/// gate. The agent is in the audit line before the delete, and a failed delete of an
/// admitted admin is logged as `admin.agent.deleted` too, with its status and code.
pub(crate) async fn delete_agent(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    agent_id: Result<Path<String>, PathRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        let admin = admin_of(&api, &headers, ip, Action::AGENT_MANAGEMENT, &mut audit).await?;
        let Ok(Path(agent_id)) = agent_id else {
            return Err(AuthError::NotFound);
        };
        let agent = path_user(&agent_id)?;
        audit.agent = Some(agent);
        let owner = api
            .auth
            .delete_enrolled_agent(agent, Some(admin))
            .await
            .map_err(|error| match error {
                AuthError::UserNotFound | AuthError::AgentNotFound | AuthError::Invalid(_) => {
                    AuthError::NotFound
                }
                other => other,
            })?;
        audit.agent_owner = Some(owner);
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    finish(result, audit)
}

/// The agent an admin reads, with its real owner, after the gate. A bad id, and an agent
/// that is pending, deleted or unknown, are `NotFound`. The agent is in the audit line
/// before the lookup, and a failed view is logged as the route's own `admin.view.*` event,
/// so probing by an admin shows which ids were tried.
async fn viewed_agent(
    api: &Api,
    agent_id: &str,
    audit: &mut OwnerAudit,
) -> Result<ViewedAgent, AuthError> {
    let agent = path_user(agent_id)?;
    audit.agent = Some(agent);
    let owner = api
        .auth
        .owner_of_agent(agent)
        .await?
        .ok_or(AuthError::NotFound)?;
    audit.agent_owner = Some(owner);
    Ok(ViewedAgent { owner, agent })
}

/// `GET /v1/admin/agents/{agent_id}/conversations`: see `agent_view::answer_conversations`.
pub(crate) async fn conversations(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    agent_id: Result<Path<String>, PathRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        admin_of(&api, &headers, ip, Action::AGENT_OWNER, &mut audit).await?;
        // A path that does not decode is as missing as one that is no id, after the gate.
        let Ok(Path(agent_id)) = agent_id else {
            return Err(AuthError::NotFound);
        };
        let viewed = viewed_agent(&api, &agent_id, &mut audit).await?;
        agent_view::answer_conversations(&api, viewed, &mut audit).await
    }
    .await;
    finish(result, audit)
}

/// `GET /v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages`: see
/// `agent_view::answer_messages`.
pub(crate) async fn messages(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    path: Result<Path<(String, String)>, PathRejection>,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        admin_of(&api, &headers, ip, Action::AGENT_OWNER, &mut audit).await?;
        let Ok(Path((agent_id, conversation_id))) = path else {
            return Err(AuthError::NotFound);
        };
        let viewed = viewed_agent(&api, &agent_id, &mut audit).await?;
        agent_view::answer_messages(&api, viewed, &conversation_id, query, &mut audit).await
    }
    .await;
    finish(result, audit)
}

/// An attachment's link: see `agent_view::answer_attachment_link`.
pub(crate) async fn attachment_link(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    path: Result<Path<(String, String, String, String)>, PathRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        admin_of(&api, &headers, ip, Action::AGENT_OWNER, &mut audit).await?;
        let Ok(Path((agent_id, conversation_id, message_id, attachment_id))) = path else {
            return Err(AuthError::NotFound);
        };
        let viewed = viewed_agent(&api, &agent_id, &mut audit).await?;
        let path = AttachmentPath {
            conversation_id,
            message_id,
            attachment_id,
        };
        agent_view::answer_attachment_link(&api, viewed, path, &mut audit).await
    }
    .await;
    finish(result, audit)
}

/// `GET /v1/admin/agents/{agent_id}/calls`: see `agent_view::answer_calls`.
pub(crate) async fn calls(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    agent_id: Result<Path<String>, PathRejection>,
    query: Result<Query<CallsQuery>, QueryRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        admin_of(&api, &headers, ip, Action::AGENT_OWNER, &mut audit).await?;
        let Ok(Path(agent_id)) = agent_id else {
            return Err(AuthError::NotFound);
        };
        let viewed = viewed_agent(&api, &agent_id, &mut audit).await?;
        agent_view::answer_calls(&api, viewed, query, &mut audit).await
    }
    .await;
    finish(result, audit)
}

fn read_after(text: &str) -> Result<Uuid, AuthError> {
    text.parse().map_err(|_| {
        AuthError::Invalid(Invalid {
            field: "after",
            reason: "expected an agent id from an earlier answer",
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::OPERATOR_PATHS;

    #[test]
    fn the_two_listeners_share_no_path() {
        for path in PUBLIC_ADMIN_PATHS {
            assert!(
                !OPERATOR_PATHS.contains(path),
                "{path} is on both listeners"
            );
            assert!(
                path.starts_with("/v1/admin/invitations") || path.starts_with("/v1/admin/agents"),
                "{path} is not under a routed prefix"
            );
        }
        for path in OPERATOR_PATHS {
            assert!(
                path.starts_with("/v1/admin/users/")
                    || path.starts_with("/v1/admin/templates")
                    || *path == "/v1/admin/operator-invitations",
                "{path} is not an operator path"
            );
        }
    }
}
