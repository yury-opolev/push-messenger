//! The admin routes of the public listener (spec 2026-12-18 invitations and admins, 7.5 and
//! 7.6): the gate every one of them starts with, the invitation routes and the list of
//! every agent. They share the `/v1/admin` prefix with the operator API but no path, and
//! the chart's Ingress names only the two prefixes below.

use std::net::IpAddr;

use axum::Json;
use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent_view::page_limit;
use crate::api::{Api, ClientIp, caller};
use crate::audit::OwnerAudit;
use crate::error::AuthError;
use crate::invitation_routes;
use crate::limits::Action;
use crate::owners::finish;
use crate::rules::Invalid;

const INVITATIONS_PATH: &str = "/v1/admin/invitations";
const REVOKE_PATH: &str = "/v1/admin/invitations/{invitation_id}/revoke";
const AGENTS_PATH: &str = "/v1/admin/agents";

/// Every path of the admin routes on the public listener. The routers are built from the
/// constants above; this table is for the test that compares it with the operator
/// listener's paths, which must share none. That test compares two lists: it cannot notice
/// a route that is missing from this table. Add each new route here too.
#[cfg(test)]
pub(crate) const PUBLIC_ADMIN_PATHS: &[&str] = &[INVITATIONS_PATH, REVOKE_PATH, AGENTS_PATH];

/// The admin routes of the public API.
pub(crate) fn admin_routes() -> Router<Api> {
    Router::new()
        .route(
            INVITATIONS_PATH,
            post(invitation_routes::create).get(invitation_routes::list),
        )
        .route(REVOKE_PATH, post(invitation_routes::revoke))
        .route(AGENTS_PATH, get(list_agents))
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
        admin_of(&api, &headers, ip, Action::AgentOwner, &mut audit).await?;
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
