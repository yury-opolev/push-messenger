//! `GET` and `PATCH /v1/users/me`: the caller's own profile.

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Api, ClientIp, JsonBody, caller};
use crate::audit::Subject;
use crate::error::AuthError;
use crate::limits::Action;
use crate::profiles::OwnProfile;

pub(crate) fn own_profile_json(profile: &OwnProfile) -> Value {
    json!({
        "user_id": profile.user_id,
        "handle": profile.handle,
        "display_name": profile.display_name,
        "email": profile.email,
        "kind": profile.kind,
        "owner_user_id": profile.owner_user_id,
        "owner_display_name": profile.owner_display_name,
        "owner_handle": profile.owner_handle,
        "is_admin": profile.is_admin,
    })
}

pub(crate) async fn own_profile(
    State(api): State<Api>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let profile = api.auth.own_profile(caller).await?;
    Ok(Json(own_profile_json(&profile)).into_response())
}

#[derive(Deserialize)]
pub(crate) struct ProfileBody {
    #[serde(default)]
    pub(crate) display_name: Option<String>,
    #[serde(default)]
    pub(crate) handle: Option<String>,
}

/// `PATCH /v1/users/me {display_name?, handle?}`: the access token is the only proof
/// needed (spec D14); a handle change is rate limited per IP and per user.
pub(crate) async fn update_profile(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<ProfileBody>,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    if body.handle.is_some() {
        let user = caller.user_id.to_string();
        api.limits
            .check(Action::HANDLE_CHANGE, ip, Some(&user))
            .await?;
    }
    let profile = api
        .auth
        .update_profile(caller, body.display_name.as_deref(), body.handle.as_deref())
        .await?;
    let mut response = Json(own_profile_json(&profile)).into_response();
    response.extensions_mut().insert(Subject {
        user: Some(caller.user_id),
        device: Some(caller.device_id),
    });
    Ok(response)
}
