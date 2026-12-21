//! The public HTTP API (spec §2, §5; Entra ID sign-in: spec 2026-10-19 §4): `/v1/auth/*`,
//! `/v1/devices/*`, `/v1/agents*`, `/v1/users*`, `/v1/templates` (spec 2026-10-26 rich
//! message templates), `/v1/calls` (call history, voice calls spec §9),
//! `/v1/calls/ice-servers` (TURN credentials, voice calls spec §8) and the routes of an
//! admin, `/v1/admin/invitations*` and `/v1/admin/agents*`, JSON in and out, plus the two
//! small pages that email links open.
//!
//! Errors are `{"error": {"code", "message", "retryable"}}` with the status of
//! [`AuthError::status`]; 429 answers carry `Retry-After`, 401 answers
//! `WWW-Authenticate: Bearer`. No answer may be cached (`Cache-Control: no-store`) except
//! the JWKS and the template catalog (`private, no-cache`, with an ETag). Pages send
//! `Referrer-Policy: no-referrer`, so the token in their URL never leaks to another site
//! (spec §5.6), and change nothing on `GET`: the change is the `POST` their button sends,
//! so a mail scanner that opens links does nothing.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{ConnectInfo, FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HeaderMap, HeaderName, HeaderValue,
    IF_NONE_MATCH, REFERRER_POLICY, RETRY_AFTER, WWW_AUTHENTICATE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{Extensions, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Form, Json, Router};
use chrono::SecondsFormat;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::audit::{self, ErrorCode, Subject};
use crate::calls::{CallCursor, CallLog};
use crate::devices::{Caller, Tokens};
use crate::directory::Directory;
use crate::error::AuthError;
use crate::identity::{IdentityState, identify};
use crate::limits::{Action, Limits};
use crate::own_profile::{ProfileBody, own_profile, update_profile};
use crate::owners::{self, AgentOwnerApi};
use crate::rules::{self, Invalid};
use crate::service::{Auth, Signup};
use crate::sign_in::sign_in;
use crate::templates::{TemplateRegistry, rfc3339};
use crate::turn::Turn;

/// Largest request body accepted.
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024;

/// What the handlers share.
#[derive(Debug, Clone)]
pub struct Api {
    pub auth: Auth,
    pub limits: Limits,
    /// The header that carries the client's IP, set by the ingress controller
    /// (`x-real-ip`); without it, the peer address. Only trust a header the proxy in front
    /// always overwrites (or, for `X-Forwarded-For`, appends to): its last entry is used.
    pub client_ip_header: Option<HeaderName>,
    /// Who may see whose profile: message-svc's `Directory` API.
    pub directory: Arc<dyn Directory>,
    /// The template registry: message-svc's `Templates` API.
    pub templates: Arc<dyn TemplateRegistry>,
    /// The call history: message-svc's `Calls` API.
    pub call_history: Arc<dyn CallLog>,
    /// TURN credentials for voice calls (`GET /v1/calls/ice-servers`).
    pub turn: Arc<Turn>,
    /// Owners acting on their agents: message-svc's `AgentOwners` API.
    pub agent_owners: Arc<dyn AgentOwnerApi>,
}

/// The router of the public API. Without email and password sign-in its routes do not
/// exist (404); `/v1/auth/{provider}` exists for each offered authenticator only, Entra
/// ID's at `/v1/auth/entra` (spec 2026-10-19 D9; pluggable identity D7).
pub fn router(api: Api) -> Router {
    Router::new()
        .merge(sign_in_routes(&api))
        .merge(account_routes())
        .merge(owner_routes())
        .merge(crate::admin_view::admin_routes())
        .route_layer(axum::middleware::from_fn_with_state(
            api.clone(),
            audit::audit,
        ))
        .fallback(missing_path)
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::map_response(no_store_by_default))
        .with_state(api)
}

/// A path no route matches answers as an admin route does to a caller who is no admin:
/// the same JSON `not_found`, so the two cannot be told apart. It is no audit event.
async fn missing_path() -> AuthError {
    AuthError::NotFound
}

/// The password routes when enabled, and one `/v1/auth/{provider}` per authenticator.
fn sign_in_routes(api: &Api) -> Router<Api> {
    let mut routes: Router<Api> = Router::new();
    if api.auth.password_enabled() {
        routes = routes
            .route("/v1/auth/signup", post(signup))
            .route("/v1/auth/verify", get(verify_page).post(verify))
            .route("/v1/auth/verify/resend", post(resend))
            .route("/v1/auth/login", post(login))
            .route("/v1/auth/password/forgot", post(forgot))
            .route("/v1/auth/password/reset", get(reset_page).post(reset));
    }
    for authenticator in api.auth.authenticators() {
        let path = format!("/v1/auth/{}", authenticator.provider());
        let state = IdentityState {
            validator: api.auth.external_validation(authenticator.provider()),
            api: api.clone(),
            authenticator,
        };
        routes = routes.route(
            &path,
            post(sign_in).route_layer(axum::middleware::from_fn_with_state(state, identify)),
        );
    }
    routes
}

/// Refresh, JWKS, devices, agent management, users, templates and calls.
fn account_routes() -> Router<Api> {
    Router::new()
        .route("/v1/auth/refresh", post(refresh))
        .route("/v1/auth/jwks", get(jwks))
        .route("/v1/devices", post(register_device).get(list_devices))
        .route("/v1/devices/{device_id}", delete(revoke_device))
        .route("/v1/agents", post(reserve_agent).get(list_agents))
        .route(
            "/v1/agents/{agent_id}",
            delete(delete_agent).patch(update_agent),
        )
        .route("/v1/users", get(profiles))
        .route("/v1/users/me", get(own_profile).patch(update_profile))
        .route("/v1/users/lookup", get(lookup))
        .route("/v1/templates", post(submit_template).get(template_catalog))
        .route("/v1/calls", get(call_history))
        .route("/v1/calls/{call_id}", delete(hide_call))
        .route("/v1/calls/ice-servers", get(ice_servers))
}

/// Every `/v1/agents/{agent_id}/...` route of an agent's owner.
fn owner_routes() -> Router<Api> {
    Router::new()
        .route(
            "/v1/agents/{agent_id}/policy",
            get(owners::get_policy).put(owners::put_policy),
        )
        .route("/v1/agents/{agent_id}/requests", get(owners::list_requests))
        .route(
            "/v1/agents/{agent_id}/requests/{user_id}/approve",
            post(owners::approve),
        )
        .route(
            "/v1/agents/{agent_id}/requests/{user_id}/decline",
            post(owners::decline),
        )
        .route(
            "/v1/agents/{agent_id}/requests/{user_id}/block",
            post(owners::block),
        )
        .route("/v1/agents/{agent_id}/contacts", get(owners::list_contacts))
        .route(
            "/v1/agents/{agent_id}/conversations",
            get(owners::conversations),
        )
        .route(
            "/v1/agents/{agent_id}/conversations/{conversation_id}/messages",
            get(owners::messages),
        )
        .route("/v1/agents/{agent_id}/calls", get(owners::calls))
        .route(
            "/v1/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link",
            get(owners::attachment_link),
        )
        .route(
            "/v1/agents/{agent_id}/contacts/{user_id}",
            delete(owners::remove_contact),
        )
        .route(
            "/v1/agents/{agent_id}/outgoing-policy",
            get(owners::get_outgoing_policy).put(owners::put_outgoing_policy),
        )
        .route(
            "/v1/agents/{agent_id}/inbound-policy",
            get(owners::get_inbound_policy).put(owners::put_inbound_policy),
        )
        .route("/v1/agents/{agent_id}/outgoing", get(owners::list_outgoing))
        .route(
            "/v1/agents/{agent_id}/outgoing/{action_id}/approve",
            post(owners::approve_outgoing),
        )
        .route(
            "/v1/agents/{agent_id}/outgoing/{action_id}/decline",
            post(owners::decline_outgoing),
        )
}

async fn no_store_by_default(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry(CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status()).expect("a valid status");
        let mut body = json!({
            "error": {
                "code": self.code(),
                "message": self.to_string(),
                "retryable": self.retryable(),
            }
        });
        if let Self::TooManyAgents { limit, count } = self {
            body["error"]["limit"] = json!(limit);
            body["error"]["count"] = json!(count);
        }
        let mut response = (status, Json(body)).into_response();
        response.extensions_mut().insert(ErrorCode(self.code()));
        let headers = response.headers_mut();
        match self {
            Self::RateLimited { retry_after_s } => {
                headers.insert(RETRY_AFTER, HeaderValue::from(retry_after_s));
            }
            Self::Unavailable => {
                headers.insert(RETRY_AFTER, HeaderValue::from_static("1"));
            }
            Self::EntraUnavailable | Self::IdentityUnavailable => {
                headers.insert(RETRY_AFTER, HeaderValue::from_static("5"));
            }
            Self::TurnUnavailable => {
                headers.insert(RETRY_AFTER, HeaderValue::from_static("30"));
            }
            Self::Unauthorized
            | Self::TokenExpired
            | Self::InvalidCredentials
            | Self::EntraTokenInvalid
            | Self::TokenInvalid
            | Self::SessionExpired => {
                headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            }
            _ => {}
        }
        response
    }
}

/// A JSON body; anything else is an `invalid` error in the API's format.
pub(crate) struct JsonBody<T>(pub(crate) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for JsonBody<T> {
    type Rejection = AuthError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|_| bad_body())
    }
}

pub(crate) fn bad_body() -> AuthError {
    AuthError::Invalid(Invalid {
        field: "body",
        reason: "expected a JSON object with the documented fields",
    })
}

/// A body from an API client (JSON) or from one of the pages (a form).
enum Submitted<T> {
    Json(T),
    Form(T),
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Submitted<T> {
    type Rejection = AuthError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let is_form = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/x-www-form-urlencoded"));
        if is_form {
            Form::<T>::from_request(request, state)
                .await
                .map(|Form(value)| Self::Form(value))
                .map_err(|_| bad_body())
        } else {
            JsonBody::<T>::from_request(request, state)
                .await
                .map(|JsonBody(value)| Self::Json(value))
        }
    }
}

/// The client's IP: from the configured header, else the peer address.
pub(crate) struct ClientIp(pub(crate) Option<IpAddr>);

impl FromRequestParts<Api> for ClientIp {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, api: &Api) -> Result<Self, Self::Rejection> {
        Ok(Self(client_ip(api, &parts.headers, &parts.extensions)))
    }
}

/// The client's IP: from the configured header, else the peer address.
pub(crate) fn client_ip(api: &Api, headers: &HeaderMap, extensions: &Extensions) -> Option<IpAddr> {
    let from_header = api.client_ip_header.as_ref().and_then(|name| {
        // The last line: a proxy that appends its own line instead of joining it must
        // not let the client's line win.
        let value = headers.get_all(name).iter().next_back()?.to_str().ok()?;
        ip_from_header(value)
    });
    let peer = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip());
    from_header.or(peer)
}

/// The client's IP in a header value: its last entry. `X-Real-IP` holds one address,
/// which ingress-nginx overwrites with the peer it saw. In `X-Forwarded-For` the client
/// writes the first entries itself and only the last is added by the proxy in front, so
/// only the last is trusted — which assumes exactly one proxy hop.
fn ip_from_header(value: &str) -> Option<IpAddr> {
    value.rsplit(',').next()?.trim().parse().ok()
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or(AuthError::Unauthorized)
}

pub(crate) async fn caller(api: &Api, headers: &HeaderMap) -> Result<Caller, AuthError> {
    api.auth.authenticate(bearer(headers)?).await
}

/// Tokens as JSON, with their user and device for the security log.
pub(crate) fn tokens_response(status: StatusCode, tokens: &Tokens) -> Response {
    let mut response = (status, Json(tokens_json(tokens))).into_response();
    response.extensions_mut().insert(Subject {
        user: Some(tokens.user_id),
        device: Some(tokens.device_id),
    });
    response
}

fn tokens_json(tokens: &Tokens) -> Value {
    json!({
        "user_id": tokens.user_id,
        "device_id": tokens.device_id,
        "token_type": "Bearer",
        "access_token": tokens.access_token,
        "expires_in_s": tokens.access_expires_in_s,
        "refresh_token": tokens.refresh_token,
        "refresh_expires_in_s": tokens.refresh_expires_in_s,
    })
}

fn check_email() -> Response {
    (StatusCode::ACCEPTED, Json(json!({"status": "check_email"}))).into_response()
}

#[derive(Deserialize)]
struct SignupBody {
    email: String,
    password: String,
    handle: String,
    display_name: String,
}

async fn signup(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<SignupBody>,
) -> Result<Response, AuthError> {
    api.limits
        .check(Action::Signup, ip, Some(&body.email))
        .await?;
    api.auth
        .signup(Signup {
            email: body.email,
            password: body.password,
            handle: body.handle,
            display_name: body.display_name,
        })
        .await?;
    Ok(check_email())
}

#[derive(Deserialize)]
struct TokenQuery {
    #[serde(default)]
    token: String,
}

#[derive(Deserialize)]
struct TokenBody {
    token: String,
}

async fn verify_page(Query(query): Query<TokenQuery>) -> Response {
    page(
        StatusCode::OK,
        "Verify your email address",
        &format!(
            r#"<form method="post" action="/v1/auth/verify"><input type="hidden" name="token" value="{}"><button type="submit">Verify my email address</button></form>"#,
            escape(&query.token)
        ),
    )
}

async fn verify(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    body: Submitted<TokenBody>,
) -> Result<Response, AuthError> {
    api.limits.check(Action::OpenLink, ip, None).await?;
    match body {
        Submitted::Json(body) => {
            api.auth.verify_email(&body.token).await?;
            Ok(Json(json!({"status": "verified"})).into_response())
        }
        Submitted::Form(body) => Ok(match api.auth.verify_email(&body.token).await {
            Ok(()) => page(
                StatusCode::OK,
                "Email address verified",
                "<p>Your email address is verified. You can sign in now.</p>",
            ),
            Err(error) => error_page(&error),
        }),
    }
}

#[derive(Deserialize)]
struct EmailBody {
    email: String,
}

async fn resend(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<EmailBody>,
) -> Result<Response, AuthError> {
    api.limits
        .check(Action::ResendVerification, ip, Some(&body.email))
        .await?;
    api.auth.resend_verification(&body.email).await?;
    Ok(check_email())
}

#[derive(Deserialize)]
struct LoginBody {
    email: String,
    password: String,
    #[serde(default)]
    device_id: Option<Uuid>,
}

async fn login(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<LoginBody>,
) -> Result<Response, AuthError> {
    api.limits
        .check(Action::Login, ip, Some(&body.email))
        .await?;
    Ok(match body.device_id {
        None => {
            let registration = api.auth.login(&body.email, &body.password).await?;
            Json(json!({
                "registration_token": registration.token,
                "expires_in_s": registration.expires_in_s,
            }))
            .into_response()
        }
        Some(device_id) => {
            let tokens = api
                .auth
                .login_device(&body.email, &body.password, device_id)
                .await?;
            tokens_response(StatusCode::OK, &tokens)
        }
    })
}

#[derive(Deserialize)]
struct AgentBody {
    handle: String,
    display_name: String,
}

async fn agent_caller(
    api: &Api,
    headers: &HeaderMap,
    ip: Option<IpAddr>,
) -> Result<Caller, AuthError> {
    let caller = caller(api, headers).await?;
    api.limits
        .check(
            Action::AgentManagement,
            ip,
            Some(&caller.user_id.to_string()),
        )
        .await?;
    Ok(caller)
}

async fn reserve_agent(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<AgentBody>,
) -> Result<Response, AuthError> {
    let caller = agent_caller(&api, &headers, ip).await?;
    let reservation = api
        .auth
        .reserve_agent(caller, &body.handle, &body.display_name)
        .await?;
    let mut response = (StatusCode::CREATED, Json(json!({
                "user_id": reservation.user_id, "enrollment_code": reservation.enrollment_code,
                "expires_in_s": crate::agents::ENROLLMENT_SECONDS, "expires_at": reservation.expires_at.to_rfc3339(),
            }))).into_response();
    response.extensions_mut().insert(Subject {
        user: Some(caller.user_id),
        device: Some(caller.device_id),
    });
    Ok(response)
}

async fn list_agents(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
) -> Result<Response, AuthError> {
    let caller = agent_caller(&api, &headers, ip).await?;
    let (agents, limit) = api.auth.owned_agents(caller).await?;
    Ok(Json(json!({"agents": agents, "limit": limit})).into_response())
}

async fn update_agent(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<ProfileBody>,
) -> Result<Response, AuthError> {
    let caller = agent_caller(&api, &headers, ip).await?;
    let id = id.parse().map_err(|_| AuthError::AgentNotFound)?;
    api.auth
        .change_agent(
            caller,
            id,
            body.handle.as_deref(),
            body.display_name.as_deref(),
            false,
        )
        .await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.extensions_mut().insert(Subject {
        user: Some(caller.user_id),
        device: Some(caller.device_id),
    });
    Ok(response)
}

async fn delete_agent(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    let caller = agent_caller(&api, &headers, ip).await?;
    let id = id.parse().map_err(|_| AuthError::AgentNotFound)?;
    api.auth.change_agent(caller, id, None, None, true).await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.extensions_mut().insert(Subject {
        user: Some(caller.user_id),
        device: Some(caller.device_id),
    });
    Ok(response)
}
#[derive(Deserialize)]
struct RefreshBody {
    refresh_token: String,
}

async fn refresh(
    State(api): State<Api>,
    JsonBody(body): JsonBody<RefreshBody>,
) -> Result<Response, AuthError> {
    let tokens = api.auth.refresh(&body.refresh_token).await?;
    Ok(tokens_response(StatusCode::OK, &tokens))
}

async fn forgot(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<EmailBody>,
) -> Result<Response, AuthError> {
    api.limits
        .check(Action::ForgotPassword, ip, Some(&body.email))
        .await?;
    api.auth.forgot_password(&body.email).await?;
    Ok(check_email())
}

async fn reset_page(Query(query): Query<TokenQuery>) -> Response {
    page(
        StatusCode::OK,
        "Choose a new password",
        &format!(
            r#"<form method="post" action="/v1/auth/password/reset"><input type="hidden" name="token" value="{}"><label>New password <input type="password" name="password" minlength="8" maxlength="128" autocomplete="new-password" required></label> <button type="submit">Set password</button></form>"#,
            escape(&query.token)
        ),
    )
}

#[derive(Deserialize)]
struct ResetBody {
    token: String,
    password: String,
}

async fn reset(
    State(api): State<Api>,
    ClientIp(ip): ClientIp,
    body: Submitted<ResetBody>,
) -> Result<Response, AuthError> {
    api.limits.check(Action::OpenLink, ip, None).await?;
    let (body, as_page) = match body {
        Submitted::Json(body) => (body, false),
        Submitted::Form(body) => (body, true),
    };
    let user = match api.auth.reset_password(&body.token, &body.password).await {
        Ok(user) => user,
        Err(error) if as_page => return Ok(error_page(&error)),
        Err(error) => return Err(error),
    };
    let mut response = if as_page {
        page(
            StatusCode::OK,
            "Password changed",
            "<p>Your password is changed and every device is signed out. Sign in again with the new password.</p>",
        )
    } else {
        Json(json!({"status": "password_changed"})).into_response()
    };
    response.extensions_mut().insert(Subject {
        user: Some(user),
        device: None,
    });
    Ok(response)
}

async fn jwks(State(api): State<Api>) -> Response {
    let mut response = Json(api.auth.tokens().jwks()).into_response();
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    response
}

#[derive(Deserialize)]
struct DeviceBody {
    name: String,
    platform: String,
    /// The client's idempotency key for this registration; its retries send it again.
    registration_id: Uuid,
}

async fn register_device(
    State(api): State<Api>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<DeviceBody>,
) -> Result<Response, AuthError> {
    let tokens = api
        .auth
        .register_device(
            bearer(&headers)?,
            body.registration_id,
            &body.name,
            &body.platform,
        )
        .await?;
    Ok(tokens_response(StatusCode::CREATED, &tokens))
}

async fn list_devices(State(api): State<Api>, headers: HeaderMap) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let devices: Vec<Value> = api
        .auth
        .list_devices(caller)
        .await?
        .into_iter()
        .map(|device| {
            json!({
                "device_id": device.device_id,
                "name": device.name,
                "platform": device.platform.as_str(),
                "created_at": device.created_at.to_rfc3339_opts(SecondsFormat::Millis, true),
                "last_seen_at": device
                    .last_seen_at
                    .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true)),
                "current": device.device_id == caller.device_id,
            })
        })
        .collect();
    Ok(Json(json!({"devices": devices})).into_response())
}

async fn revoke_device(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let device_id: Uuid = device_id.parse().map_err(|_| AuthError::DeviceNotFound)?;
    api.auth.revoke_device(caller, device_id).await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.extensions_mut().insert(Subject {
        user: Some(caller.user_id),
        device: Some(device_id),
    });
    Ok(response)
}

#[derive(Deserialize)]
struct HandleQuery {
    #[serde(default)]
    handle: String,
}

async fn lookup(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Query(query): Query<HandleQuery>,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let user = caller.user_id.to_string();
    api.limits
        .check(Action::HandleLookup, ip, Some(&user))
        .await?;
    let profile = api.auth.lookup(&query.handle).await?;
    Ok(Json(json!({
        "user_id": profile.user_id,
        "handle": profile.handle,
        "display_name": profile.display_name,
        "kind": profile.kind,
        "owner_user_id": profile.owner_user_id,
        "owner_display_name": profile.owner_display_name,
        "owner_handle": profile.owner_handle,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct IdsQuery {
    #[serde(default)]
    ids: String,
}

/// `GET /v1/users?ids=…`: the profiles of the listed users that the caller shares a
/// contact or a conversation with (message-svc decides), and the caller's own. Others are
/// left out, as are unknown ids: the answer never tells which ids exist. A deleted account
/// the caller may see is a tombstone: `deleted: true`, `state: "deleted"`, its `kind`, a
/// neutral `display_name`, an empty `handle` and a null `owner_user_id`; live profiles carry
/// `deleted: false`, `state: "active"`. An agent's profile names its owner
/// (`owner_display_name`, `owner_handle`) for the notice clients show.
async fn profiles(
    State(api): State<Api>,
    headers: HeaderMap,
    Query(query): Query<IdsQuery>,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let ids = rules::user_ids(&query.ids)?;
    let mut visible = api.directory.visible_users(caller.user_id, &ids).await?;
    // Defence in depth: never show a profile that was not asked for, whatever the answer.
    visible.retain(|user| ids.binary_search(user).is_ok());
    let profiles = api.auth.profiles(&visible).await?;
    let users: Vec<Value> = profiles.iter().map(profile_json).collect();
    Ok(Json(json!({ "users": users })).into_response())
}

/// A profile as `GET /v1/users` shows it.
pub(crate) fn profile_json(profile: &crate::profiles::PublicProfile) -> Value {
    json!({
        "user_id": profile.user_id,
        "handle": profile.handle,
        "display_name": profile.display_name,
        "kind": profile.kind,
        "owner_user_id": profile.owner_user_id,
        "owner_display_name": profile.owner_display_name,
        "owner_handle": profile.owner_handle,
        "deleted": profile.deleted,
        "state": profile.state(),
    })
}

/// `GET /v1/calls/ice-servers` (spec 2026-11-03 voice calls §8): the caller's ICE servers
/// for `RTCPeerConnection`, `{"ice_servers": [{urls, username?, credential?}],
/// "expires_at", "relay"}`; `turn_unavailable` (503) instead of servers that could not
/// work. Credentials are scoped to the caller and never logged.
async fn ice_servers(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let user = caller.user_id.to_string();
    api.limits
        .check(Action::TurnCredentials, ip, Some(&user))
        .await?;
    let servers = api.turn.ice_servers(caller.user_id).await?;
    Ok(Json(json!({
        "ice_servers": servers.servers,
        "expires_at": servers.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "relay": servers.relay,
    }))
    .into_response())
}

/// Whether the body is declared as JSON (`application/json`, any parameters).
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

/// `POST /v1/templates` with a tpl/1 definition (JSON, at most 16 KiB): stored as pending
/// for review (spec 2026-10-26 rich message templates, D6), 201
/// `{template, status, title, submitted_at}`. The body goes to message-svc byte for byte:
/// it parses the definition strictly itself. Rate limited per IP and per user.
async fn submit_template(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    body: Body,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    let submitted = async {
        if !is_json(&headers) {
            return Err(template_body());
        }
        let definition = to_bytes(body, MAX_BODY_BYTES)
            .await
            .map_err(|_| template_body())?;
        api.limits
            .check(
                Action::TemplateSubmit,
                ip,
                Some(&caller.user_id.to_string()),
            )
            .await?;
        let summary = api
            .templates
            .submit(caller.user_id, definition.to_vec())
            .await?;
        Ok((
            StatusCode::CREATED,
            Json(json!({
                "template": summary.template,
                "status": summary.status.as_str(),
                "title": summary.title,
                "submitted_at": rfc3339(summary.submitted_at),
            })),
        )
            .into_response())
    }
    .await;
    // On refusals too, so the security log names who was refused.
    let mut response = submitted.unwrap_or_else(IntoResponse::into_response);
    response.extensions_mut().insert(Subject {
        user: Some(caller.user_id),
        device: Some(caller.device_id),
    });
    Ok(response)
}

fn template_body() -> AuthError {
    AuthError::Invalid(Invalid {
        field: "body",
        reason: "expected a JSON template definition (application/json) of at most 16 KiB",
    })
}

#[derive(Deserialize)]
struct CatalogQuery {
    #[serde(default)]
    since: Option<String>,
}

/// `GET /v1/templates?since=N` (N ≥ 0, default 0): the approved and revoked versions
/// changed after N (spec 2026-10-26 rich message templates, D8),
/// `{seq, more, templates: [{template, status, seq, definition?}]}`, with the ETag
/// `"tpl-<since>-<seq>"`; 304 when `If-None-Match` names it (or is `*`). Rate limited per
/// IP and per user.
async fn template_catalog(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    query: Result<Query<CatalogQuery>, QueryRejection>,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    api.limits
        .check(
            Action::TemplateCatalog,
            ip,
            Some(&caller.user_id.to_string()),
        )
        .await?;
    let since = match query.map(|Query(query)| query.since) {
        Ok(None) => 0,
        Ok(Some(since)) => since
            .parse::<i64>()
            .ok()
            .filter(|since| *since >= 0)
            .ok_or_else(bad_since)?,
        Err(_) => return Err(bad_since()),
    };
    let catalog = api.templates.catalog(since, 0).await?;
    let etag = format!("\"tpl-{since}-{}\"", catalog.seq);
    let cache = [
        (
            ETAG,
            HeaderValue::from_str(&etag).expect("digits and ASCII"),
        ),
        (CACHE_CONTROL, HeaderValue::from_static("private, no-cache")),
    ];
    if none_match(&headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, cache).into_response());
    }
    let templates: Vec<Value> = catalog
        .entries
        .into_iter()
        .map(|entry| {
            let mut answer = json!({
                "template": entry.template,
                "status": entry.status.as_str(),
                "seq": entry.seq,
            });
            if let (Some(definition), Value::Object(fields)) = (entry.definition, &mut answer) {
                fields.insert("definition".to_owned(), definition);
            }
            answer
        })
        .collect();
    Ok((
        cache,
        Json(json!({"seq": catalog.seq, "more": catalog.more, "templates": templates})),
    )
        .into_response())
}

fn bad_since() -> AuthError {
    AuthError::Invalid(Invalid {
        field: "since",
        reason: "expected a whole number of at least 0",
    })
}

#[derive(Deserialize)]
struct CallsQuery {
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

/// `GET /v1/calls?before=<cursor>&since=<cursor>&limit=N` (voice calls spec §9): the
/// caller's own calls they did not hide, newest first, strictly older than `before` and
/// newer than `since` when given, at most `limit` (1 to 100, default 50):
/// `{calls: [{call_id, peer_user_id, direction, started_at, answered_at?, ended_at,
/// duration_s, outcome, cursor}], next?}`. `next` (the last call's cursor) is present when
/// the page is full: ask again with `before=<next>`. Rate limited per IP and per user.
async fn call_history(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    query: Result<Query<CallsQuery>, QueryRejection>,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    api.limits
        .check(Action::CallHistory, ip, Some(&caller.user_id.to_string()))
        .await?;
    let Ok(Query(query)) = query else {
        return Err(AuthError::Invalid(Invalid {
            field: "query",
            reason: "expected before, since and limit only once each",
        }));
    };
    let limit = match query.limit.as_deref() {
        None => 50,
        Some(limit) => limit
            .parse::<u32>()
            .ok()
            .filter(|limit| (1..=100).contains(limit))
            .ok_or(AuthError::Invalid(Invalid {
                field: "limit",
                reason: "expected a whole number from 1 to 100",
            }))?,
    };
    let before = call_cursor(query.before.as_deref(), "before")?;
    let since = call_cursor(query.since.as_deref(), "since")?;
    let calls = api
        .call_history
        .history(caller.user_id, before, since, limit)
        .await?;
    let mut answer = json!({
        "calls": calls.iter().map(|call| call.to_json()).collect::<Vec<_>>(),
    });
    if let (Some(last), true, Value::Object(fields)) =
        (calls.last(), calls.len() == limit as usize, &mut answer)
    {
        fields.insert("next".to_owned(), Value::String(last.cursor.encode()));
    }
    Ok(Json(answer).into_response())
}

fn call_cursor(text: Option<&str>, field: &'static str) -> Result<Option<CallCursor>, AuthError> {
    text.map(|text| {
        CallCursor::decode(text).ok_or(AuthError::Invalid(Invalid {
            field,
            reason: "expected a cursor from an earlier answer",
        }))
    })
    .transpose()
}

/// `DELETE /v1/calls/{call_id}`: hides the call from the caller's own history only; the
/// other participant still sees it. 204 whether or not the caller had such a call, so the
/// answer never tells which calls exist. Rate limited per IP and per user.
async fn hide_call(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Path(call_id): Path<String>,
) -> Result<Response, AuthError> {
    let caller = caller(&api, &headers).await?;
    api.limits
        .check(Action::CallHistory, ip, Some(&caller.user_id.to_string()))
        .await?;
    let call = call_id.parse::<Uuid>().map_err(|_| {
        AuthError::Invalid(Invalid {
            field: "call_id",
            reason: "expected a call id (a UUID)",
        })
    })?;
    api.call_history.hide(caller.user_id, call).await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.extensions_mut().insert(Subject {
        user: Some(caller.user_id),
        device: Some(caller.device_id),
    });
    Ok(response)
}

/// Whether `If-None-Match` names `etag` (weakly compared, as RFC 9110 asks) or is `*`.
fn none_match(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

/// A small HTML page with the headers every link page needs.
fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title}</title></head><body><main><h1>{title}</h1>{body}</main></body></html>"#,
        title = escape(title),
    );
    let mut response = (status, Html(html)).into_response();
    let headers = response.headers_mut();
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; form-action 'self'; frame-ancestors 'none'"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn error_page(error: &AuthError) -> Response {
    let status = StatusCode::from_u16(error.status()).expect("a valid status");
    let message = match error {
        AuthError::LinkExpired => "This link has expired. Ask for a new one.".to_owned(),
        AuthError::LinkInvalid => "This link is not valid, or it was used already.".to_owned(),
        other => other.to_string(),
    };
    let mut response = page(
        status,
        "Something went wrong",
        &format!("<p>{}</p>", escape(&message)),
    );
    response.extensions_mut().insert(ErrorCode(error.code()));
    response
}

/// Escapes text for HTML content and attribute values.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_covers_markup_and_quotes() {
        assert_eq!(
            escape(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }

    #[test]
    fn errors_answer_with_their_status_code_and_headers() {
        let response = AuthError::RateLimited { retry_after_s: 42 }.into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[RETRY_AFTER], "42");
        let response = AuthError::Unauthorized.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[WWW_AUTHENTICATE], "Bearer");
        let response = AuthError::EntraUnavailable.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "5");
        let response = AuthError::SessionExpired.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[WWW_AUTHENTICATE], "Bearer");
    }

    #[test]
    fn invitation_errors_send_no_www_authenticate() {
        for error in [AuthError::InvitationRequired, AuthError::InvitationInvalid] {
            let response = error.into_response();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(response.headers().get(WWW_AUTHENTICATE).is_none());
        }
    }

    #[test]
    fn identity_refusals_answer_their_codes() {
        for (error, status, code) in [
            (AuthError::TokenInvalid, 401, "token_invalid"),
            (AuthError::IdentityUnavailable, 503, "identity_unavailable"),
            (AuthError::SignInNotPermitted, 403, "sign_in_not_permitted"),
        ] {
            assert_eq!((error.status(), error.code()), (status, code));
        }
        let response = AuthError::TokenInvalid.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[WWW_AUTHENTICATE], "Bearer");
        let response = AuthError::IdentityUnavailable.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "5");
        assert!(AuthError::IdentityUnavailable.retryable());
        assert!(!AuthError::SignInNotPermitted.retryable());
        assert!(!AuthError::TokenInvalid.retryable());
    }

    #[test]
    fn the_client_ip_is_the_last_entry_the_proxy_wrote() {
        let parsed = |value: &str| ip_from_header(value).map(|ip| ip.to_string());
        assert_eq!(parsed("203.0.113.7").as_deref(), Some("203.0.113.7"));
        // A client-supplied first entry is ignored.
        assert_eq!(
            parsed("10.9.9.9, 198.51.100.4").as_deref(),
            Some("198.51.100.4")
        );
        assert_eq!(parsed(" 2001:db8::1 ").as_deref(), Some("2001:db8::1"));
        assert_eq!(parsed("198.51.100.4, unknown"), None);
        assert_eq!(parsed(""), None);
    }

    const AGENT: &str = "0190e2a0-0000-7000-8000-000000000001";
    const OTHER: &str = "0190e2a0-0000-7000-8000-000000000002";

    /// Every method and path the router serves, with ids made up.
    fn served_routes() -> Vec<(&'static str, String)> {
        let agent = format!("/v1/agents/{AGENT}");
        let mut routes: Vec<(&'static str, String)> = [
            ("POST", "/v1/auth/signup"),
            ("GET", "/v1/auth/verify"),
            ("POST", "/v1/auth/verify"),
            ("POST", "/v1/auth/verify/resend"),
            ("POST", "/v1/auth/login"),
            ("POST", "/v1/auth/password/forgot"),
            ("GET", "/v1/auth/password/reset"),
            ("POST", "/v1/auth/password/reset"),
            ("POST", "/v1/auth/entra"),
            ("POST", "/v1/auth/refresh"),
            ("GET", "/v1/auth/jwks"),
            ("POST", "/v1/devices"),
            ("GET", "/v1/devices"),
            ("POST", "/v1/agents"),
            ("GET", "/v1/agents"),
            ("GET", "/v1/users"),
            ("GET", "/v1/users/me"),
            ("PATCH", "/v1/users/me"),
            ("GET", "/v1/users/lookup"),
            ("POST", "/v1/templates"),
            ("GET", "/v1/templates"),
            ("GET", "/v1/calls"),
            ("GET", "/v1/calls/ice-servers"),
            ("POST", "/v1/admin/invitations"),
            ("GET", "/v1/admin/invitations"),
            ("GET", "/v1/admin/agents"),
        ]
        .map(|(method, path)| (method, path.to_owned()))
        .to_vec();
        routes.extend([
            ("DELETE", format!("/v1/devices/{OTHER}")),
            ("DELETE", format!("/v1/calls/{OTHER}")),
            ("DELETE", agent.clone()),
            ("PATCH", agent.clone()),
            ("POST", format!("/v1/admin/invitations/{OTHER}/revoke")),
            ("GET", format!("/v1/admin/agents/{AGENT}/conversations")),
            (
                "GET",
                format!("/v1/admin/agents/{AGENT}/conversations/{OTHER}/messages"),
            ),
            (
                "GET",
                format!(
                    "/v1/admin/agents/{AGENT}/conversations/{OTHER}/messages/{OTHER}/attachments/{OTHER}/link"
                ),
            ),
            ("GET", format!("/v1/admin/agents/{AGENT}/calls")),
        ]);
        for (method, tail) in [
            ("GET", "policy"),
            ("PUT", "policy"),
            ("GET", "requests"),
            ("POST", &format!("requests/{OTHER}/approve")),
            ("POST", &format!("requests/{OTHER}/decline")),
            ("POST", &format!("requests/{OTHER}/block")),
            ("GET", "contacts"),
            ("GET", "conversations"),
            ("GET", &format!("conversations/{OTHER}/messages")),
            ("GET", "calls"),
            (
                "GET",
                &format!("conversations/{OTHER}/messages/{OTHER}/attachments/{OTHER}/link"),
            ),
            ("DELETE", &format!("contacts/{OTHER}")),
            ("GET", "outgoing-policy"),
            ("PUT", "outgoing-policy"),
            ("GET", "inbound-policy"),
            ("PUT", "inbound-policy"),
            ("GET", "outgoing"),
            ("POST", &format!("outgoing/{OTHER}/approve")),
            ("POST", &format!("outgoing/{OTHER}/decline")),
        ] {
            routes.push((method, format!("{agent}/{tail}")));
        }
        routes
    }

    async fn status_without_token(router: &axum::Router, method: &str, path: &str) -> StatusCode {
        use tower::ServiceExt;
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        router.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn every_public_route_answers_as_before() {
        let world = crate::tests::world(crate::tests::Offer::Both).await;
        for (method, path) in served_routes() {
            let status = status_without_token(&world.router, method, &path).await;
            assert_ne!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
        }
    }

    #[tokio::test]
    async fn an_unknown_path_is_404() {
        let world = crate::tests::world(crate::tests::Offer::Both).await;
        let status = status_without_token(&world.router, "GET", "/v1/nothing").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
