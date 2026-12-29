//! The operator route that ends a pause of contact requests (docs/contact-requests.md).

use axum::Json;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{AdminApi, read_selector};
use crate::error::AuthError;

/// `POST /v1/admin/users/end-contact-pause {selector…}`: `{user_id, paused_until}`, the time at
/// which the pause would have ended, or null when the user was not paused. It is for people and
/// for agents.
pub(super) async fn end_contact_pause(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let selector = read_selector(request).await?;
    let user_id = admin.auth.find_user(&selector).await?;
    let paused_until = admin.contact_pauses.end(user_id).await?;
    let paused_until = paused_until.map(|until| until.to_rfc3339());
    let (was_paused, selector) = (paused_until.is_some(), selector.kind());
    let ip = ip.map(tracing::field::display);
    tracing::warn!(
        target: "security", event = "auth.admin.contact_pause_ended",
        actor = "admin_token", %user_id, was_paused, selector, ip,
        "an operator ended a pause of contact requests"
    );
    Ok(Json(json!({"user_id": user_id, "paused_until": paused_until})).into_response())
}
