//! The operator routes for people (spec 2026-12-18 invitations and admins, 7.4 and 7.4a):
//! make or clear an admin, read the flag, disable and enable a person, delete an agent, and
//! make an invitation that no person made. They are served only on the operator listener, like the
//! rest of the admin API.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, Request, State};
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::{AdminApi, AgentLimitQuery, RevokeBody, invalid, read_body, read_selector};
use crate::error::AuthError;
use crate::invitations::read_invitation_request;

/// `POST /v1/admin/users/admin {selector…, is_admin: bool}`: `{user_id, handle, is_admin}`.
pub(super) async fn set_admin(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let mut body: serde_json::Map<String, Value> =
        serde_json::from_slice(&read_body(request).await?)
            .map_err(|_| invalid("expected a user selector and is_admin"))?;
    let is_admin = body
        .remove("is_admin")
        .and_then(|value| value.as_bool())
        .ok_or_else(|| invalid("is_admin is required and must be true or false"))?;
    let selector = serde_json::from_value::<RevokeBody>(Value::Object(body))
        .map_err(|_| invalid("expected exactly one user selector"))?
        .selector()?;
    let user_id = admin.auth.find_user(&selector).await?;
    let (flag, old) = admin.auth.set_admin_flag(user_id, is_admin).await?;
    tracing::warn!(
        target: "security", event = "auth.admin.admin_flag_changed",
        actor = "admin_token", %user_id, old_value = %old, new_value = %is_admin,
        selector = selector.kind(), ip = ip.map(tracing::field::display),
        "an operator changed the admin flag"
    );
    Ok(Json(flag.to_json()).into_response())
}

/// `GET /v1/admin/users/admin?user_id|handle`: `{user_id, handle, is_admin}`.
pub(super) async fn get_admin(
    State(admin): State<AdminApi>,
    headers: HeaderMap,
    extensions: Extensions,
    query: Result<Query<AgentLimitQuery>, QueryRejection>,
) -> Result<Response, AuthError> {
    let ip = admin.admit(&headers, &extensions).await?;
    let Query(query) = query.map_err(|_| invalid("expected user_id or handle"))?;
    let selector = query.selector()?;
    let user_id = admin.auth.find_user(&selector).await?;
    let flag = admin.auth.admin_flag(user_id).await?;
    tracing::info!(
        target: "security", event = "auth.admin.admin_flag_read",
        actor = "admin_token", %user_id, selector = selector.kind(),
        ip = ip.map(tracing::field::display), "an operator read the admin flag"
    );
    Ok(Json(flag.to_json()).into_response())
}

/// `POST /v1/admin/users/disable {selector…}`: `{user_id, handle, disabled_at,
/// devices_revoked}`.
pub(super) async fn disable_person(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let selector = read_selector(request).await?;
    let user_id = admin.auth.find_user(&selector).await?;
    let disabled = admin.auth.disable_person(user_id).await?;
    tracing::warn!(
        target: "security", event = "auth.admin.user_disabled",
        actor = "admin_token", %user_id, devices_revoked = disabled.devices_revoked,
        admin_flag_cleared = disabled.was_admin,
        invitations_revoked = disabled.invitations_revoked,
        selector = selector.kind(), ip = ip.map(tracing::field::display),
        "an operator disabled a person"
    );
    Ok(Json(disabled.to_json()).into_response())
}

/// `POST /v1/admin/users/enable {selector…}`: `{user_id, handle, disabled_at: null}`.
pub(super) async fn enable_person(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let selector = read_selector(request).await?;
    let user_id = admin.auth.find_user(&selector).await?;
    let (user_id, handle) = admin.auth.enable_person(user_id).await?;
    tracing::warn!(
        target: "security", event = "auth.admin.user_enabled",
        actor = "admin_token", %user_id, selector = selector.kind(),
        ip = ip.map(tracing::field::display),
        "an operator enabled a person"
    );
    let answer = json!({"user_id": user_id, "handle": handle, "disabled_at": null});
    Ok(Json(answer).into_response())
}

/// `POST /v1/admin/users/delete-agent {selector…}`: `{user_id, owner_user_id}`. Does what the
/// owner's delete does, for an enrolled agent whose owner may be disabled. A person or an
/// app account is `invalid`, a waiting or deleted agent `agent_not_found`. Nobody is told:
/// no email, no notice.
pub(super) async fn delete_agent(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let selector = read_selector(request).await?;
    let user_id = admin.auth.find_user(&selector).await?;
    let owner_user_id = admin.auth.delete_enrolled_agent(user_id, None).await?;
    tracing::warn!(
        target: "security", event = "auth.admin.agent_deleted",
        actor = "admin_token", %user_id, %owner_user_id, selector = selector.kind(),
        ip = ip.map(tracing::field::display), "an operator deleted an agent"
    );
    Ok(Json(json!({"user_id": user_id, "owner_user_id": owner_user_id})).into_response())
}

/// `POST /v1/admin/operator-invitations {note?, lifetime_hours?}`: 201 `{invitation_id,
/// code, expires_at}`. The operator made it, so it has no creator. The code is in this
/// answer only; it never reaches a log.
pub(super) async fn operator_invitation(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let bytes = read_body(request).await?;
    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|_| invalid("expected a JSON object with only note and lifetime_hours"))?
    };
    let created = admin
        .auth
        .create_invitation(None, read_invitation_request(&body)?)
        .await?;
    tracing::warn!(
        target: "security", event = "auth.admin.invitation_created",
        actor = "admin_token", invitation_id = %created.invitation_id,
        ip = ip.map(tracing::field::display),
        "an operator made an invitation"
    );
    Ok((StatusCode::CREATED, Json(created.to_json())).into_response())
}
