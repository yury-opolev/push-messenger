//! `/v1/devices/current/push`: whether and how the caller's own device is notified while its
//! app is closed. The device comes from the access token only, so nobody can name another one.
//!
//! | Request | Answer |
//! |---|---|
//! | `GET` | `{public_key, subscribed, calls, missed_calls, messages, session_*}` |
//! | `PUT {endpoint, p256dh, auth, calls, missed_calls, messages?, session_*?}` | `{who_key}` |
//! | `DELETE` | 204, also when there was no subscription |
//!
//! `session_*` stands for `session_questions`, `session_finished` and `session_messages`, the
//! choices for the person's own sessions. A `PUT` without one keeps what is stored. A `GET` leaves
//! the three out while message-svc is older and does not know them.
//!
//! `p256dh`, `auth` and `who_key` are base64url without padding, as a browser writes them. The
//! app repeats the PUT at each start: a subscription that is not renewed for 30 days ends.
//! `who_key` is a secret of the device; message-svc's `web_push::who` describes its use.
//!
//! Every request answers `not_found` (404) while web push is off, and to an agent. While
//! message-svc does not know a new device yet it answers `unavailable` (503), and a PUT does so
//! for some seconds after a password reset. Both are retryable.

use std::net::IpAddr;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agents::HUMAN_ACCOUNT;
use crate::api::{Api, ClientIp, JsonBody, caller};
use crate::devices::Caller;
use crate::error::AuthError;
use crate::limits::Action;
use crate::push_subscriptions::{AUTH, NewPushSubscription, P256DH, PushSwitches};
use crate::rules::Invalid;
use crate::service::Auth;

pub(crate) fn push_routes() -> Router<Api> {
    Router::new().route(
        "/v1/devices/current/push",
        get(read).put(subscribe).delete(unsubscribe),
    )
}

/// The caller, once they are within the rate limit of `action` and known to be a person.
async fn person(
    api: &Api,
    headers: &HeaderMap,
    ip: Option<IpAddr>,
    action: Action,
) -> Result<Caller, AuthError> {
    let caller = caller(api, headers).await?;
    let user = caller.user_id.to_string();
    api.limits.check(action, ip, Some(&user)).await?;
    if !api.auth.is_person(caller.user_id).await? {
        return Err(AuthError::NotFound);
    }
    Ok(caller)
}

impl Auth {
    /// Whether `user_id` is a person: not an agent, and not an app account.
    async fn is_person(&self, user_id: Uuid) -> Result<bool, AuthError> {
        let is_person = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM auth.user_account a WHERE a.user_id = $1 \
             AND {HUMAN_ACCOUNT})"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(is_person)
    }
}

async fn read(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
) -> Result<Json<Value>, AuthError> {
    let caller = person(&api, &headers, ip, Action::PUSH_SUBSCRIPTION).await?;
    let state = api.push_subscriptions.get(caller).await?;
    let switches = state.switches.unwrap_or_default();
    let mut answer = json!({
        "public_key": state.public_key,
        "subscribed": state.switches.is_some(),
        "calls": switches.calls,
        "missed_calls": switches.missed_calls,
        "messages": switches.messages,
    });
    if state.has_session_switches {
        for (name, choice) in [
            ("session_questions", switches.session_questions),
            ("session_finished", switches.session_finished),
            ("session_messages", switches.session_messages),
        ] {
            answer[name] = json!(choice.unwrap_or_default());
        }
    }
    Ok(Json(answer))
}

#[derive(Deserialize)]
struct SubscriptionBody {
    endpoint: String,
    p256dh: String,
    auth: String,
    #[serde(flatten)]
    switches: PushSwitches,
}

fn decoded(text: &str, invalid: Invalid) -> Result<Vec<u8>, AuthError> {
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| AuthError::Invalid(invalid))
}

/// message-svc checks what the values mean; here they only have to be base64url.
async fn subscribe(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<SubscriptionBody>,
) -> Result<Json<Value>, AuthError> {
    let caller = person(&api, &headers, ip, Action::PUSH_SUBSCRIPTION).await?;
    let subscription = NewPushSubscription {
        p256dh: decoded(&body.p256dh, P256DH)?,
        auth: decoded(&body.auth, AUTH)?,
        endpoint: body.endpoint,
        switches: body.switches,
    };
    let who_key = api.push_subscriptions.put(caller, subscription).await?;
    Ok(Json(json!({ "who_key": URL_SAFE_NO_PAD.encode(who_key) })))
}

async fn unsubscribe(
    State(api): State<Api>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
) -> Result<StatusCode, AuthError> {
    let caller = person(&api, &headers, ip, Action::PUSH_UNSUBSCRIBE).await?;
    api.push_subscriptions.delete(caller).await?;
    Ok(StatusCode::NO_CONTENT)
}
