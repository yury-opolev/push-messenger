//! The routes of the admin listener. Every response is JSON with `Cache-Control: no-store`.
//!
//! | Route | Does |
//! |---|---|
//! | `GET /v1/audit/status` | Reads the status of the trail. |
//! | `POST /v1/audit/exports` | Exports days of the trail into a package at an allowed target. |
//! | `POST /v1/audit/loads` | Loads finalized days back into the hot store for a time. |
//! | `POST /v1/audit/erasures` | Destroys the data keys of an account, so its sealed payloads cannot be read. |
//!
//! A caller is checked before its body is read. A refusal is logged on the `security` target,
//! with the address and the reason, never the credential. An address that fails ten times in
//! a minute is refused until the minute is over.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, HeaderValue};
use axum::http::request::Parts;
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use push_audit::record::{Day, Timestamp};
use serde::Serialize;
use serde_json::json;
use tokio::task::JoinHandle;

use super::actions::{ActionError, AdminActions};
use super::auth::{Authenticator, Refusal};
use super::erasure::{ErasureBody, validate_erasure};
use super::limiter::FailureLimiter;
use super::request::{ExportBody, Invalid, LoadBody, validate, validate_load};
use crate::access::AdminActor;

/// The largest request body.
const MAX_BODY_BYTES: usize = 4 * 1024;

/// What the routes share.
#[derive(Clone)]
pub struct AdminState {
    pub auth: Arc<Authenticator>,
    pub limiter: Arc<FailureLimiter>,
    pub actions: Arc<dyn AdminActions>,
}

pub fn router(state: AdminState) -> Router {
    Router::new()
        .route("/v1/audit/status", get(status))
        .route("/v1/audit/exports", post(export))
        .route("/v1/audit/loads", post(load))
        .route("/v1/audit/erasures", post(erase))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(map_response(no_store))
        .with_state(state)
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": code, "message": message }))).into_response()
}

/// An admin who passed the check.
struct Admin(AdminActor);

impl FromRequestParts<AdminState> for Admin {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Admin, Response> {
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>();
        let address = peer.map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |peer| peer.0.ip());
        let now = Instant::now();
        if state.limiter.blocked(address, now) {
            refused(address, "rate_limited");
            return Err(failure(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_failures",
                "too many failed sign-ins; try again in a minute",
            ));
        }
        match state.auth.identify(&parts.headers).await {
            Ok(identity) => Ok(Admin(AdminActor {
                id: identity.id,
                session: identity.session,
                client_ip: peer.map(|peer| peer.0.ip().to_string()),
            })),
            Err(refusal) => {
                if refusal != Refusal::Unavailable {
                    state.limiter.failed(address, now);
                }
                Err(refused_response(address, refusal))
            }
        }
    }
}

/// Logs a refusal on the security target: the address and the reason, never the credential.
fn refused(address: IpAddr, reason: &str) {
    tracing::warn!(
        target: "security",
        event = "audit.admin.refused",
        ip = %address,
        reason,
        "an admin request was refused"
    );
}

fn refused_response(address: IpAddr, refusal: Refusal) -> Response {
    match refusal {
        Refusal::Unauthorized(reason) => {
            refused(address, reason);
            failure(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "sign in as an audit admin",
            )
        }
        Refusal::Forbidden(reason) => {
            refused(address, reason);
            failure(
                StatusCode::FORBIDDEN,
                "forbidden",
                "this account is not an audit admin",
            )
        }
        Refusal::Unavailable => {
            refused(address, "keys_unavailable");
            failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "sign-in is not available now",
            )
        }
    }
}

async fn status(State(state): State<AdminState>, Admin(actor): Admin) -> Response {
    let actions = state.actions.clone();
    finished(tokio::spawn(async move { actions.status(&actor).await })).await
}

async fn export(
    State(state): State<AdminState>,
    Admin(actor): Admin,
    body: Result<Json<ExportBody>, JsonRejection>,
) -> Response {
    let input = match checked(body, validate) {
        Ok(input) => input,
        Err(response) => return *response,
    };
    // The export runs in a task of its own: a caller that hangs up must not cut it off
    // between its access record and its cleanup.
    let actions = state.actions.clone();
    finished(tokio::spawn(
        async move { actions.export(&actor, input).await },
    ))
    .await
}

async fn load(
    State(state): State<AdminState>,
    Admin(actor): Admin,
    body: Result<Json<LoadBody>, JsonRejection>,
) -> Response {
    let input = match checked(body, validate_load) {
        Ok(input) => input,
        Err(response) => return *response,
    };
    // Like an export, a load goes on when the caller hangs up: a half-loaded day is dropped
    // and loaded again, but its access record must not be left without its answer.
    let actions = state.actions.clone();
    finished(tokio::spawn(
        async move { actions.load(&actor, input).await },
    ))
    .await
}

async fn erase(
    State(state): State<AdminState>,
    Admin(actor): Admin,
    body: Result<Json<ErasureBody>, JsonRejection>,
) -> Response {
    let input = match checked(body, validate_erasure) {
        Ok(input) => input,
        Err(response) => return *response,
    };
    // Like an export, an erasure goes on when the caller hangs up: the keys may be gone
    // before the record of their destruction is queued, and the task finishes both.
    let actions = state.actions.clone();
    finished(tokio::spawn(
        async move { actions.erase(&actor, input).await },
    ))
    .await
}

/// The body of a request, parsed and checked as of today, or the response that refuses it.
fn checked<B, I>(
    body: Result<Json<B>, JsonRejection>,
    validate: impl FnOnce(B, Day) -> Result<I, Invalid>,
) -> Result<I, Box<Response>> {
    let Json(body) = body.map_err(|rejection| {
        Box::new(failure(
            rejection.status(),
            "invalid_request",
            "the body is not a valid request",
        ))
    })?;
    let today = Timestamp(Utc::now()).day();
    validate(body, today).map_err(|Invalid(message)| {
        Box::new(failure(StatusCode::BAD_REQUEST, "invalid_request", message))
    })
}
/// The response for an action that ran in a task.
async fn finished<T: Serialize>(task: JoinHandle<Result<T, ActionError>>) -> Response {
    match task.await.unwrap_or_else(|error| Err(interrupted(&error))) {
        Ok(done) => Json(done).into_response(),
        Err(error) => action_failure(&error),
    }
}
/// The failure of an action whose task panicked or was cancelled.
fn interrupted(error: &tokio::task::JoinError) -> ActionError {
    ActionError::Unavailable(format!("the action did not finish: {error}"))
}

fn action_failure(error: &ActionError) -> Response {
    let (status, code) = match error {
        ActionError::Busy => (StatusCode::SERVICE_UNAVAILABLE, "busy"),
        ActionError::ErasureOff => (StatusCode::CONFLICT, "erasure_off"),
        ActionError::LegalHold => (StatusCode::CONFLICT, "legal_hold"),
        ActionError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        other => bad_request(other),
    };
    if let ActionError::Unavailable(reason) = error {
        tracing::error!(error = %reason, "an admin action failed");
    }
    let message = match error {
        ActionError::Unavailable(_) => "the trail cannot do that now; see the service log",
        other => &other.to_string(),
    };
    failure(status, code, message)
}

/// The code of a request that the trail refuses because of what it asks.
fn bad_request(error: &ActionError) -> (StatusCode, &'static str) {
    let code = match error {
        ActionError::TargetNotAllowed => "target_not_allowed",
        ActionError::TargetUnsupported => "target_unsupported",
        ActionError::TargetMalformed => "target_malformed",
        ActionError::HotOff => "hot_store_off",
        _ => "load_too_large",
    };
    (StatusCode::BAD_REQUEST, code)
}
