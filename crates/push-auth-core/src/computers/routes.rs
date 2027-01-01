//! The routes of computers, `/v1/computers*`. The owner's routes take a person's access token;
//! the others take the assertion of the computer. Codes stand in answers only, never in a log.

use std::net::IpAddr;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::approval::Connection;
use super::grants::{ComputerCode, GRANT_SECONDS, TYPED_CODE_SECONDS};
use super::life::ComputerInfo;
use super::{ConnectProof, GrantRequest};
use crate::api::{Api, ClientIp, JsonBody, bad_body, caller};
use crate::audit::Subject;
use crate::devices::Caller;
use crate::error::AuthError;
use crate::limits::Action;
use crate::owners::path_user;

/// The routes; none without computers, so each path answers as an unknown one.
pub(crate) fn computer_routes(api: &Api) -> Router<Api> {
    if api.auth.computers.is_none() {
        return Router::new();
    }
    Router::new()
        .route("/v1/computers", get(list).post(connect))
        .route("/v1/computers/config", get(config))
        .route("/v1/computers/grants", post(grant))
        .route("/v1/computers/codes", post(typed_code))
        .route("/v1/computers/disconnect", post(leave))
        .route(
            "/v1/computers/sessions",
            get(other_sessions).post(open_session),
        )
        .route(
            "/v1/computers/{computer_id}",
            patch(rename).delete(disconnect),
        )
        .route("/v1/computers/status", post(status))
        .route("/v1/computers/{computer_id}/seen", post(seen))
        .route("/v1/computers/{computer_id}/approve", post(approve))
}

/// Counts a request that carries the assertion `token`: for the address, and for the computer if
/// a connected one signed it.
async fn count(api: &Api, ip: Option<IpAddr>, token: &str) -> Result<(), AuthError> {
    api.limits.check(Action::COMPUTER_KEY, ip, None).await?;
    let computer = api.auth.computer_that_signed(token).await?;
    count_computer(api, computer).await
}

async fn count_computer(api: &Api, computer: Option<Uuid>) -> Result<(), AuthError> {
    let Some(computer) = computer else {
        return Ok(());
    };
    let computer = computer.to_string();
    api.limits
        .check(Action::CONNECTED_COMPUTER, None, Some(&computer))
        .await
}

/// `GET /v1/computers/config`: what a program needs before it connects. It needs no sign-in.
async fn config(State(api): State<Api>, ClientIp(ip): ClientIp) -> Result<Json<Value>, AuthError> {
    api.limits.check(Action::COMPUTER_KEY, ip, None).await?;
    let settings = api.auth.computer_settings()?;
    Ok(Json(json!({
        "audience": settings.audience, "web_url": settings.web_url,
        "typed_codes": settings.typed_codes,
    })))
}

/// The signed-in person behind an owner's route.
async fn person(api: &Api, headers: &HeaderMap, ip: ClientIp) -> Result<Caller, AuthError> {
    let caller = caller(api, headers).await?;
    let user = caller.user_id.to_string();
    api.limits
        .check(Action::AGENT_MANAGEMENT, ip.0, Some(&user))
        .await?;
    api.auth.require_person(caller).await?;
    Ok(caller)
}

#[derive(Deserialize)]
struct GrantBody {
    name: String,
    key_thumbprint: String,
    challenge: String,
}

/// `POST /v1/computers/grants {name, key_thumbprint, challenge}`: the person agreed on the
/// connect page. 201 `{code, expires_at, expires_in_s}`.
async fn grant(
    State(api): State<Api>,
    headers: HeaderMap,
    ip: ClientIp,
    JsonBody(body): JsonBody<GrantBody>,
) -> Result<Response, AuthError> {
    let owner = person(&api, &headers, ip).await?;
    let request = GrantRequest {
        name: &body.name,
        key_thumbprint: &body.key_thumbprint,
        challenge: &body.challenge,
    };
    let code = api.auth.grant_computer(owner, request).await?;
    Ok(code_answer(owner, &code, GRANT_SECONDS))
}

/// `POST /v1/computers/codes`: a code to type into the program, answered as a grant.
async fn typed_code(
    State(api): State<Api>,
    headers: HeaderMap,
    ip: ClientIp,
) -> Result<Response, AuthError> {
    let owner = person(&api, &headers, ip).await?;
    let code = api.auth.computer_enrollment_code(owner).await?;
    Ok(code_answer(owner, &code, TYPED_CODE_SECONDS))
}

fn code_answer(owner: Caller, code: &ComputerCode, seconds: u32) -> Response {
    let body = json!({
        "code": code.code, "expires_at": time(code.expires_at), "expires_in_s": seconds,
    });
    about(owner, (StatusCode::CREATED, Json(body)))
}

#[derive(Deserialize)]
struct ConnectBody {
    token: String,
    code: Option<String>,
    verifier: Option<String>,
    enrollment_code: Option<String>,
    name: Option<String>,
}

impl ConnectBody {
    /// One way to connect, and all of it.
    fn proof(&self) -> Option<ConnectProof<'_>> {
        let part = Option::as_deref;
        match (
            part(&self.code),
            part(&self.verifier),
            part(&self.enrollment_code),
            part(&self.name),
        ) {
            (Some(code), Some(verifier), None, None) => {
                Some(ConnectProof::Granted { code, verifier })
            }
            (None, None, Some(code), Some(name)) => Some(ConnectProof::Typed { code, name }),
            _ => None,
        }
    }
}

/// `POST /v1/computers {token, code, verifier}` or `{token, enrollment_code, name}`:
/// 201 `{computer_id}`. After a typed code always 403 `approval_needed`: the computer waits.
async fn connect(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<ConnectBody>,
) -> Result<Response, AuthError> {
    // For the address only: a code connects, and no computer is needed for it.
    api.limits.check(Action::COMPUTER_KEY, ip, None).await?;
    let proof = body.proof().ok_or_else(bad_body)?;
    let computer = api.auth.connect_computer(&body.token, proof).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "computer_id": computer })),
    )
        .into_response())
}

#[derive(Deserialize)]
struct LeaveBody {
    token: String,
}

/// `POST /v1/computers/disconnect {token}`: the computer disconnects itself.
async fn leave(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<LeaveBody>,
) -> Result<StatusCode, AuthError> {
    count(&api, ip, &body.token).await?;
    api.auth.disconnect_by_key(&body.token).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/computers/status {token}`: `{state, computer_id}`, where `state` is `waiting`,
/// `connected` or `over`, and only a connected computer has an id.
async fn status(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<LeaveBody>,
) -> Result<Json<Value>, AuthError> {
    api.limits.check(Action::COMPUTER_KEY, ip, None).await?;
    Ok(Json(match api.auth.connection_of(&body.token).await? {
        Connection::Waiting => json!({ "state": "waiting" }),
        Connection::Connected(id) => json!({ "state": "connected", "computer_id": id }),
        Connection::Over => json!({ "state": "over" }),
    }))
}

#[derive(Deserialize)]
struct SessionBody {
    token: String,
    display_name: String,
}

/// `POST /v1/computers/sessions {token, display_name}`: the agent of a session, 201 when it is
/// new and 200 when it was there: `{user_id, registration_token, expires_in_s, created}`.
async fn open_session(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<SessionBody>,
) -> Result<Response, AuthError> {
    count(&api, ip, &body.token).await?;
    let agent = api
        .auth
        .open_session(&body.token, &body.display_name)
        .await?;
    let status = if agent.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let answer = json!({
        "user_id": agent.user_id,
        "registration_token": agent.registration.token,
        "expires_in_s": agent.registration.expires_in_s,
        "created": agent.created,
    });
    Ok((status, Json(answer)).into_response())
}

/// `GET /v1/computers/sessions`, for the agent of a session: the other sessions of its owner,
/// `{sessions: [{user_id, handle, display_name, computer_id, computer_name, online}]}`. `online`
/// is null when that is not known now. The handle is here because a profile shows it only to a
/// contact, and two sessions have to find each other before their first message. It names them and shows nothing of their chats.
async fn other_sessions(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
) -> Result<Json<Value>, AuthError> {
    let agent = caller(&api, &headers).await?;
    api.limits.check(Action::COMPUTER_KEY, ip, None).await?;
    count_computer(&api, api.auth.computer_of_agent(agent.user_id).await?).await?;
    let sessions = api.auth.other_sessions(agent.user_id).await?;
    Ok(Json(json!({ "sessions": sessions })))
}

/// `GET /v1/computers`: `{computers: [...]}`, oldest first.
async fn list(
    State(api): State<Api>,
    headers: HeaderMap,
    ip: ClientIp,
) -> Result<Json<Value>, AuthError> {
    let owner = person(&api, &headers, ip).await?;
    let directory = api.directory.as_ref();
    api.auth.wake_sessions(directory, owner.user_id).await;
    let computers = api.auth.computers_of(owner).await?;
    let computers: Vec<Value> = computers.iter().map(computer_json).collect();
    Ok(Json(json!({ "computers": computers })))
}

fn computer_json(computer: &ComputerInfo) -> Value {
    json!({
        "computer_id": computer.computer_id,
        "name": computer.name,
        "key_thumbprint": computer.key_thumbprint,
        "connected_at": time(computer.connected_at),
        "last_used_at": time(computer.last_used_at),
        "state": computer.state.as_str(),
        "sessions": computer.sessions,
        "connected_by": computer.connected_by,
        "is_new": computer.is_new,
        "approval": computer.approval.as_ref().map(|approval| json!({
            "name": approval.name, "expires_at": time(approval.expires_at),
        })),
    })
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

/// `PATCH /v1/computers/{computer_id} {name}`.
async fn rename(
    State(api): State<Api>,
    headers: HeaderMap,
    ip: ClientIp,
    Path(computer): Path<String>,
    JsonBody(body): JsonBody<NameBody>,
) -> Result<Response, AuthError> {
    let owner = person(&api, &headers, ip).await?;
    let computer: Uuid = path_user(&computer)?;
    api.auth
        .rename_computer(owner, computer, &body.name)
        .await?;
    Ok(about(owner, StatusCode::NO_CONTENT))
}

/// `DELETE /v1/computers/{computer_id}`: the owner disconnects a computer.
async fn disconnect(
    State(api): State<Api>,
    headers: HeaderMap,
    ip: ClientIp,
    Path(computer): Path<String>,
) -> Result<Response, AuthError> {
    let owner = person(&api, &headers, ip).await?;
    let computer: Uuid = path_user(&computer)?;
    api.auth.disconnect_computer(owner, computer).await?;
    Ok(about(owner, StatusCode::NO_CONTENT))
}

#[derive(Deserialize)]
struct ApproveBody {
    key_thumbprint: String,
}

/// `POST /v1/computers/{computer_id}/approve {key_thumbprint}`: the person approves the computer
/// with the thumbprint that they saw. 204.
async fn approve(
    State(api): State<Api>,
    headers: HeaderMap,
    ip: ClientIp,
    Path(computer): Path<String>,
    JsonBody(body): JsonBody<ApproveBody>,
) -> Result<StatusCode, AuthError> {
    let owner = person(&api, &headers, ip).await?;
    let computer: Uuid = path_user(&computer)?;
    let approved = api
        .auth
        .approve_computer(owner, computer, &body.key_thumbprint);
    approved.await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/computers/{computer_id}/seen`: the person has seen the new computer.
async fn seen(
    State(api): State<Api>,
    headers: HeaderMap,
    ip: ClientIp,
    Path(computer): Path<String>,
) -> Result<StatusCode, AuthError> {
    let owner = person(&api, &headers, ip).await?;
    let computer: Uuid = path_user(&computer)?;
    api.auth.see_computer(owner, computer).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `answer`, with the person for the security log.
fn about(owner: Caller, answer: impl IntoResponse) -> Response {
    let mut response = answer.into_response();
    response.extensions_mut().insert(Subject {
        user: Some(owner.user_id),
        device: Some(owner.device_id),
    });
    response
}

fn time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}
