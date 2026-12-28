//! `POST /v1/auth/{provider}`: sign-in with an external identity.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::api::{Api, JsonBody, bad_body};
use crate::audit::Subject;
use crate::error::AuthError;
use crate::external::NewAccount;
use crate::identity::Principal;
use crate::session_routes::tokens_response;

#[derive(Deserialize)]
pub(crate) struct SignInBody {
    /// The handle of a new account; ignored once the account exists.
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    device_id: Option<Uuid>,
    #[serde(default)]
    enrollment_code: Option<String>,
    /// The invitation of a new person; ignored once the account exists.
    #[serde(default)]
    invitation_code: Option<String>,
    /// `cookie`: the browser keeps the refresh token of the device in a cookie.
    session: Option<String>,
}

/// `POST /v1/auth/{provider} {token?, handle?, device_id?, enrollment_code?,
/// invitation_code?, session?}` (spec 2026-10-19 Entra ID sign-in D10, pluggable identity D5), behind
/// the identity middleware, which put the principal here: without `device_id` a
/// registration token, as `POST /v1/auth/login` answers; with it, new tokens for that
/// active device and a new session. An enrollment code goes with neither a device nor an
/// invitation. Without a device, `session` is only checked: the registration asks again.
pub(crate) async fn sign_in(
    State(api): State<Api>,
    Extension(principal): Extension<Principal>,
    JsonBody(body): JsonBody<SignInBody>,
) -> Result<Response, AuthError> {
    let new_account = NewAccount {
        handle: body.handle.as_deref(),
        invitation_code: body.invitation_code.as_deref(),
    };
    if body.enrollment_code.is_some()
        && (body.device_id.is_some() || body.invitation_code.is_some())
    {
        return Err(bad_body());
    }
    let kind = api
        .auth
        .asked_session_of(&principal.provider, body.session.as_deref())?;
    Ok(match body.device_id {
        None => {
            let signed_in = match body.enrollment_code.as_deref() {
                Some(code) => api.auth.enroll_agent(&principal, code).await?,
                None => api.auth.join_external(&principal, new_account).await?,
            };
            let mut response = Json(json!({
                "user_id": signed_in.user_id,
                "registration_token": signed_in.registration.token,
                "expires_in_s": signed_in.registration.expires_in_s,
            }))
            .into_response();
            response.extensions_mut().insert(Subject {
                user: Some(signed_in.user_id),
                device: None,
            });
            response
        }
        Some(device_id) => {
            let tokens = api
                .auth
                .join_external_device_as(&principal, new_account, device_id, kind)
                .await?;
            tokens_response(StatusCode::OK, kind, &tokens)
        }
    })
}
