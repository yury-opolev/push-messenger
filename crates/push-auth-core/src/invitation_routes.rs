//! The invitation routes of an admin on the public listener (spec 2026-12-18 invitations and
//! admins, 7.5): make, list and revoke. Each starts with the admin gate, so everyone but an
//! admin gets a 404. The code is in the answer to the make route only; it never reaches the
//! audit line, which holds ids and a count.

use axum::Json;
use axum::body::Bytes;
use axum::extract::Path;
use axum::extract::State;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::admin_view::admin_of;
use crate::api::{Api, ClientIp, bad_body};
use crate::audit::OwnerAudit;
use crate::error::AuthError;
use crate::invitations::{InvitationRecord, read_invitation_request};
use crate::limits::Action;
use crate::owners::{finish, path_user};

/// `POST /v1/admin/invitations {note?, lifetime_hours?}`: 201 `{invitation_id, code,
/// expires_at}`. An empty body asks for the defaults.
pub(crate) async fn create(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        let admin = admin_of(&api, &headers, ip, Action::AGENT_MANAGEMENT, &mut audit).await?;
        let request = read_invitation_request(&read_json(body)?)?;
        let created = api.auth.create_invitation(Some(admin), request).await?;
        audit.invitation = Some(created.invitation_id);
        Ok((StatusCode::CREATED, Json(created.to_json())).into_response())
    }
    .await;
    finish(result, audit)
}

/// The JSON object of a body; an empty body is `{}`.
fn read_json(body: Result<Bytes, BytesRejection>) -> Result<Value, AuthError> {
    let bytes = body.map_err(|_| bad_body())?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| bad_body())
}

/// `GET /v1/admin/invitations`: `{invitations: [...]}`, newest first, every admin's.
pub(crate) async fn list(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        admin_of(&api, &headers, ip, Action::AGENT_MANAGEMENT, &mut audit).await?;
        let invitations = api.auth.list_invitations().await?;
        audit.count = Some(invitations.len());
        let listed: Vec<Value> = invitations.iter().map(InvitationRecord::to_json).collect();
        Ok(Json(json!({ "invitations": listed })).into_response())
    }
    .await;
    finish(result, audit)
}

/// `POST /v1/admin/invitations/{invitation_id}/revoke`: the invitation, as listed. A used,
/// expired or revoked one comes back unchanged; an unknown id is 404.
pub(crate) async fn revoke(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    invitation_id: Result<Path<String>, PathRejection>,
) -> Response {
    let mut audit = OwnerAudit::default();
    let result = async {
        admin_of(&api, &headers, ip, Action::AGENT_MANAGEMENT, &mut audit).await?;
        // A path that does not decode is as missing as one that is no id, after the gate.
        let Ok(Path(invitation_id)) = invitation_id else {
            return Err(AuthError::NotFound);
        };
        let invitation_id: Uuid = path_user(&invitation_id)?;
        audit.invitation = Some(invitation_id);
        let record = api.auth.revoke_invitation(invitation_id).await?;
        audit.invitation_state = Some(record.state.as_str());
        Ok(Json(record.to_json()).into_response())
    }
    .await;
    finish(result, audit)
}
