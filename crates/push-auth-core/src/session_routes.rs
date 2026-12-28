//! The routes of browser sessions and their cookie (docs/browser-sessions.md):
//! `POST /v1/auth/session/renew` and `DELETE /v1/auth/session`. A browser sends the cookie by
//! itself, so both routes also ask for a header that another site cannot send.

use axum::extract::{FromRequestParts, State};
use axum::http::header::{COOKIE, HeaderMap, HeaderValue, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{Extensions, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{Api, JsonBody};
use crate::audit::Subject;
use crate::browser_sessions::SessionKind;
use crate::devices::Tokens;
use crate::error::AuthError;

/// The cookie. A browser takes a name with `__Host-` only from this very host, over HTTPS and
/// for every path, so no other host can set it.
const COOKIE_NAME: &str = "__Host-push_session";
const ATTRIBUTES: &str = "Path=/; Secure; HttpOnly; SameSite=Strict";

const SESSION_ROUTE: &str = "/v1/auth/session";

pub(crate) fn session_routes() -> Router<Api> {
    Router::new()
        .route("/v1/auth/session/renew", post(renew))
        .route(SESSION_ROUTE, delete(sign_out))
}

/// Tokens as JSON, with their user and device for the security log. The refresh token of a
/// cookie session is in the cookie and nowhere else.
pub(crate) fn tokens_response(status: StatusCode, kind: SessionKind, tokens: &Tokens) -> Response {
    let mut body = tokens_json(tokens);
    if kind == SessionKind::Ordinary {
        body["refresh_token"] = json!(tokens.refresh_token);
    }
    let mut response = (status, Json(body)).into_response();
    response.extensions_mut().insert(Subject {
        user: Some(tokens.user_id),
        device: Some(tokens.device_id),
    });
    if kind == SessionKind::Cookie {
        let max_age = tokens.refresh_expires_in_s;
        set_cookie(&mut response, &tokens.refresh_token, max_age);
    }
    response
}

fn tokens_json(tokens: &Tokens) -> Value {
    json!({
        "user_id": tokens.user_id,
        "device_id": tokens.device_id,
        "token_type": "Bearer",
        "access_token": tokens.access_token,
        "expires_in_s": tokens.access_expires_in_s,
        "refresh_expires_in_s": tokens.refresh_expires_in_s,
    })
}

fn set_cookie(response: &mut Response, token: &str, max_age: i64) {
    let cookie = format!("{COOKIE_NAME}={token}; {ATTRIBUTES}; Max-Age={max_age}");
    let mut value = HeaderValue::try_from(cookie).expect("a refresh token is base64url");
    // Whoever prints the headers sees no token.
    value.set_sensitive(true);
    response.headers_mut().insert(SET_COOKIE, value);
}

fn delete_cookie(response: &mut Response) {
    set_cookie(response, "", 0);
}

/// The token in the cookie of a request. `None` without the cookie, and also when the name
/// comes twice: then nobody can say which one is right.
fn session_token(headers: &HeaderMap) -> Option<String> {
    let mut found = headers
        .get_all(COOKIE)
        .iter()
        .flat_map(|line| line.as_bytes().split(|byte| *byte == b';'))
        .filter_map(|pair| {
            pair.trim_ascii()
                .strip_prefix(COOKIE_NAME.as_bytes())?
                .strip_prefix(b"=")
        });
    let token = found.next()?;
    let is_only_one = found.next().is_none();
    is_only_one.then(|| String::from_utf8_lossy(token).into_owned())
}

/// Proof that a page of this very origin sent the request. `X-Push-Session` makes a browser
/// ask first when another origin wants to send it, and this API allows no other origin.
/// `Sec-Fetch-Site` is what the browser itself says.
struct SameOrigin;

impl<S: Send + Sync> FromRequestParts<S> for SameOrigin {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let is_marked = parts
            .headers
            .get("x-push-session")
            .is_some_and(|value| value == "1");
        let is_same_origin = parts
            .headers
            .get_all("sec-fetch-site")
            .iter()
            .all(|value| value == "same-origin");
        if is_marked && is_same_origin {
            Ok(Self)
        } else {
            Err(AuthError::ForbiddenOrigin)
        }
    }
}

#[derive(Deserialize)]
struct RenewBody {
    /// As in `POST /v1/auth/refresh`.
    request_id: Option<Uuid>,
}

async fn renew(
    State(api): State<Api>,
    _: SameOrigin,
    headers: HeaderMap,
    JsonBody(body): JsonBody<RenewBody>,
) -> Response {
    let Some(token) = session_token(&headers) else {
        return AuthError::NoSession.into_response();
    };
    let kind = SessionKind::Cookie;
    match api.auth.renew_as(kind, &token, body.request_id).await {
        Ok(tokens) => tokens_response(StatusCode::OK, kind, &tokens),
        Err(error) => refused(error),
    }
}

/// The answer to a renewal that failed. The cookie goes only when its token is dead for good.
fn refused(error: AuthError) -> Response {
    let is_dead = matches!(error, AuthError::Unauthorized | AuthError::SessionExpired);
    let mut response = error.into_response();
    if is_dead {
        delete_cookie(&mut response);
    }
    response
}

async fn sign_out(
    State(api): State<Api>,
    _: SameOrigin,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let revoked = match session_token(&headers) {
        Some(token) => api.auth.revoke_cookie_device(&token).await?,
        None => None,
    };
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Some(device) = revoked {
        response.extensions_mut().insert(Subject {
            user: Some(device.user_id),
            device: Some(device.device_id),
        });
    }
    delete_cookie(&mut response);
    Ok(response)
}

/// Whether this answers a sign-out that found no device to revoke, which is no security event.
pub(crate) fn revoked_nothing(method: &Method, route: &str, extensions: &Extensions) -> bool {
    method == Method::DELETE && route == SESSION_ROUTE && extensions.get::<Subject>().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_in(lines: &[&str]) -> Option<String> {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append(COOKIE, HeaderValue::from_str(line).unwrap());
        }
        session_token(&headers)
    }

    #[test]
    fn the_cookie_is_found_by_its_whole_name() {
        for lines in [
            &["__Host-push_session=abc"][..],
            &["a=1; __Host-push_session=abc; b=2"],
            &["a=1", "__Host-push_session=abc"],
            &["a=1;__Host-push_session=abc;"],
        ] {
            assert_eq!(token_in(lines).as_deref(), Some("abc"), "{lines:?}");
        }
        for lines in [
            &[][..],
            &["push_session=abc"],
            &["__Host-push_session2=abc"],
            &["x__Host-push_session=abc"],
            &["__host-push_session=abc"],
            &["__Host-push_session"],
        ] {
            assert_eq!(token_in(lines), None, "{lines:?}");
        }
    }

    #[test]
    fn a_name_that_comes_twice_is_no_session() {
        for lines in [
            &["__Host-push_session=a; __Host-push_session=b"][..],
            &["__Host-push_session=a", "__Host-push_session=a"],
        ] {
            assert_eq!(token_in(lines), None, "{lines:?}");
        }
    }

    #[test]
    fn only_a_dead_token_takes_the_cookie_away() {
        for error in [AuthError::Unauthorized, AuthError::SessionExpired] {
            let response = refused(error);
            assert_eq!(
                response.headers()[SET_COOKIE],
                "__Host-push_session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
            );
        }
        for error in [
            AuthError::RateLimited { retry_after_s: 1 },
            AuthError::Unavailable,
            AuthError::SignInNotPermitted,
        ] {
            let response = refused(error.clone());
            assert!(!response.headers().contains_key(SET_COOKIE), "{error:?}");
        }
    }

    #[test]
    fn the_token_is_hidden_when_headers_are_printed() {
        let mut response = StatusCode::OK.into_response();
        set_cookie(&mut response, "never-shown", 5);
        assert!(!format!("{:?}", response.headers()).contains("never-shown"));
    }
}
