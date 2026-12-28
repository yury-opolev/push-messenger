//! Security events: one structured log line, under the `security` target, for every
//! security-relevant outcome of the public API — sign-ins (email and password, Entra
//! ID, an agent's key or an external authenticator), refused tokens, rate limits, bad
//! links, password resets, device changes. A middleware classifies each answer by its
//! route, status and error code, so no handler can forget to log.
//!
//! The line carries the event name, the route, the status, the error code, the client IP
//! and, where the answer knows them, the user and device ids; never an email address, a
//! password or a token. Failures log at `warn`, successes at `info`.

use std::net::IpAddr;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use uuid::Uuid;

use crate::api::{Api, client_ip};
use crate::audit_rules::{
    EVENT_RULES, When, admin_event, admin_view_event, find_event, join_event, owner_event,
};
use crate::identity::AGENT_KEY_ROUTE;
use crate::session_routes::revoked_nothing;

/// The error code of a refused request ([`crate::AuthError::code`]), attached to its
/// answer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ErrorCode(pub &'static str);

/// Whose account or device a request concerned, attached to its answer by the handler
/// that knows.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Subject {
    pub user: Option<Uuid>,
    pub device: Option<Uuid>,
}

/// What an owner route of an agent concerned (spec 2026-11-06 agent connections D11; spec
/// 2026-11-09 proactive agents D14), attached to its answer: ids, a kind, a count and the
/// policy, never content.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OwnerAudit {
    /// The signed-in caller, the owner if the route succeeded.
    pub owner: Option<Uuid>,
    /// The agent, once the caller was found to own it.
    pub agent: Option<Uuid>,
    /// The user acted on (a requester or a contact).
    pub peer: Option<Uuid>,
    /// The conversation read.
    pub conversation: Option<Uuid>,
    /// How many items the answer held.
    pub count: Option<usize>,
    /// The policy read or set (the connection or the inbound policy).
    pub policy: Option<&'static str>,
    /// The outgoing policies read or set, in the order of
    /// [`crate::owners::OUTGOING_KINDS`]; logged as `policy`.
    pub outgoing: Option<[&'static str; 4]>,
    /// The waiting action decided.
    pub action: Option<Uuid>,
    /// Its kind (`request`, `chat`, `group`, `invite`, `call`).
    pub kind: Option<&'static str>,
    /// The invitation an admin made or asked to revoke; logged as `invitation_id`.
    pub invitation: Option<Uuid>,
    /// How that invitation stands after a revoke, which leaves a used or expired one as it
    /// was.
    pub invitation_state: Option<&'static str>,
    /// Whether the admin gate let the caller in: a later 404 is then a mistake of an
    /// admin, not a refusal of somebody else.
    pub admitted: bool,
    /// The true owner of the agent an admin read; logged as `owner_id`. In the admin
    /// routes `owner` holds the admin.
    pub agent_owner: Option<Uuid>,
}

impl OwnerAudit {
    /// The policy as logged: `requests:ask chats:ask groups:off calls:off` for the outgoing
    /// policies.
    fn policy(&self) -> Option<String> {
        match self.outgoing {
            Some(outgoing) => Some(
                crate::owners::OUTGOING_KINDS
                    .iter()
                    .zip(outgoing)
                    .map(|(kind, policy)| format!("{kind}:{policy}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            None => self.policy.map(str::to_owned),
        }
    }
}

/// Logs the security event of every answer that has one.
pub(crate) async fn audit(State(api): State<Api>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_default();
    let ip = client_ip(&api, request.headers(), request.extensions());
    let response = next.run(request).await;
    let status = response.status();
    let code = response.extensions().get::<ErrorCode>().map(|code| code.0);
    let event = if let Some(refused) = join_event(status, code) {
        Some(refused)
    } else if route == AGENT_KEY_ROUTE && api.auth.agent_key_offered() {
        sign_in_event(
            status,
            code,
            "auth.agent-key.success",
            "auth.agent-key.failure",
        )
    } else if api.auth.is_external_route(&route) {
        external_event(status, code)
    } else {
        event(&method, &route, status, code)
    };
    let event = event.filter(|_| !revoked_nothing(&method, &route, response.extensions()));
    let owner = response.extensions().get::<OwnerAudit>().copied();
    let event = admitted_view_event(&method, &route, owner)
        .or_else(|| event.filter(|event| !is_refusal_of_an_admin(event, owner)));
    if let Some(event) = event {
        let mut subject = response
            .extensions()
            .get::<Subject>()
            .copied()
            .unwrap_or_default();
        if let Some(owner) = owner {
            subject.user = subject.user.or(owner.owner);
        }
        log(event, &route, status, code, ip, subject, owner);
    }
    response
}

/// The event of a route an admitted admin read or deleted by, whatever the answer was: a
/// failed one is logged as the route's own event (the line carries the status and the
/// code), so probing by an admin shows. `admin.refused` stays for everyone else.
fn admitted_view_event(
    method: &Method,
    route: &str,
    owner: Option<OwnerAudit>,
) -> Option<&'static str> {
    owner
        .is_some_and(|owner| owner.admitted)
        .then(|| admin_view_event(method, route))
        .flatten()
}

/// An `admin.refused` for a caller the gate admitted: spec 7.8 keeps that event for others.
/// [`admitted_view_event`] has already named the view routes, so this is about the
/// invitation routes.
fn is_refusal_of_an_admin(event: &str, owner: Option<OwnerAudit>) -> bool {
    event == "admin.refused" && owner.is_some_and(|owner| owner.admitted)
}

fn log(
    event: &'static str,
    route: &str,
    status: StatusCode,
    code: Option<&str>,
    ip: Option<IpAddr>,
    subject: Subject,
    owner: Option<OwnerAudit>,
) {
    let status = status.as_u16();
    let ip = ip.map(tracing::field::display);
    let user_id = subject.user.map(tracing::field::display);
    let device_id = subject.device.map(tracing::field::display);
    let owner = owner.unwrap_or_default();
    let agent_id = owner.agent.map(tracing::field::display);
    let peer_id = owner.peer.map(tracing::field::display);
    let conversation_id = owner.conversation.map(tracing::field::display);
    let count = owner.count;
    let policy = owner.policy();
    let policy = policy.as_deref();
    let action_id = owner.action.map(tracing::field::display);
    let kind = owner.kind;
    let invitation_id = owner.invitation.map(tracing::field::display);
    let invitation_state = owner.invitation_state;
    let owner_id = owner.agent_owner.map(tracing::field::display);
    if (200..300).contains(&status) {
        tracing::info!(target: "security", event, route, status, code, ip, user_id, device_id, agent_id, peer_id, conversation_id, count, policy, action_id, kind, invitation_id, invitation_state, owner_id, "security event");
    } else {
        tracing::warn!(target: "security", event, route, status, code, ip, user_id, device_id, agent_id, peer_id, conversation_id, count, policy, action_id, kind, invitation_id, invitation_state, owner_id, "security event");
    }
}

/// The event of an answer, if it is security-relevant. Unavailable answers (503) are
/// not: they say nothing about the caller.
pub(crate) fn event(
    method: &Method,
    route: &str,
    status: StatusCode,
    code: Option<&str>,
) -> Option<&'static str> {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Some("auth.rate_limited");
    }
    if status == StatusCode::SERVICE_UNAVAILABLE {
        return None;
    }
    if status != StatusCode::UNAUTHORIZED
        && let Some(event) = owner_event(method, route, status.is_success())
            .or_else(|| admin_event(method, route, status))
    {
        return Some(event);
    }
    if let Some(event) = find_event(EVENT_RULES, method, route, status, code) {
        return event;
    }
    When::Unauthorized
        .holds(status, code)
        .then_some("auth.token.refused")
}

/// The event of an answer of `POST /v1/auth/{provider}` for `entra-app`, an OpenID
/// provider or the external authenticator (spec 2026-10-19 pluggable identity, D9), by
/// its status and security-relevant error code. Ordinary malformed bodies are not audited. A provider that
/// keeps the id `entra` keeps Entra ID's events instead.
pub(crate) fn external_event(status: StatusCode, code: Option<&str>) -> Option<&'static str> {
    sign_in_event(
        status,
        code,
        "auth.external.success",
        "auth.external.failure",
    )
}

/// The event of an answer of a sign-in by token, `success` or `failure`, by its status
/// and security-relevant error code: rate limits are `auth.rate_limited`, and
/// unavailable answers and ordinary malformed bodies (400 other than
/// `enrollment_invalid`) are not audited.
pub(crate) fn sign_in_event(
    status: StatusCode,
    code: Option<&str>,
    success: &'static str,
    failure: &'static str,
) -> Option<&'static str> {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Some("auth.rate_limited");
    }
    if status == StatusCode::SERVICE_UNAVAILABLE
        || (status == StatusCode::BAD_REQUEST && code != Some("enrollment_invalid"))
    {
        return None;
    }
    Some(if status.is_success() {
        success
    } else {
        failure
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_enrollment_codes_are_security_relevant_bad_requests() {
        use axum::response::IntoResponse;

        let response = crate::AuthError::EnrollmentInvalid.into_response();
        let code = response.extensions().get::<ErrorCode>().unwrap().0;
        assert_eq!(code, "enrollment_invalid");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            external_event(response.status(), Some(code)),
            Some("auth.external.failure"),
            "bad, expired and spent codes share the actual EnrollmentInvalid response"
        );
    }

    #[test]
    fn only_a_403_for_want_of_an_invitation_is_a_refused_join() {
        for (status, code, expected) in [
            (403, Some("invitation_required"), Some("auth.join.refused")),
            (403, Some("invitation_invalid"), Some("auth.join.refused")),
            (403, Some("sign_in_not_permitted"), None),
            (403, None, None),
            (400, Some("invitation_invalid"), None),
            (200, None, None),
        ] {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(join_event(status, code), expected, "{status} {code:?}");
        }
    }

    #[test]
    fn each_admin_route_maps_to_its_event_and_a_refusal_to_admin_refused() {
        use crate::audit_rules::ADMIN_EVENTS;

        let events: Vec<&str> = ADMIN_EVENTS.iter().map(|(_, _, event)| *event).collect();
        assert_eq!(
            events,
            [
                "admin.invitation.created",
                "admin.invitation.listed",
                "admin.invitation.revoked",
                "admin.view.agents",
                "admin.agent.deleted",
                "admin.view.conversations",
                "admin.view.history",
                "admin.view.attachment_link",
                "admin.view.calls",
            ]
        );
        for (method, route, expected) in ADMIN_EVENTS {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            let of =
                |status: u16| event(&method, route, StatusCode::from_u16(status).unwrap(), None);
            assert_eq!(of(200), Some(*expected), "{route}");
            assert_eq!(of(201), Some(*expected), "{route}");
            assert_eq!(of(404), Some("admin.refused"), "{route}");
            assert_eq!(of(400), None, "{route}");
            assert_eq!(of(401), Some("auth.token.refused"), "{route}");
            assert_eq!(of(429), Some("auth.rate_limited"), "{route}");
        }
        let get = Method::GET;
        let status = StatusCode::NOT_FOUND;
        assert_eq!(event(&get, "/v1/admin/users/admin", status, None), None);
    }

    #[test]
    fn head_is_audited_as_get() {
        use crate::audit_rules::{admin_event, owner_event};

        let ok = StatusCode::OK;
        assert_eq!(
            admin_event(&Method::HEAD, "/v1/admin/agents", ok),
            Some("admin.view.agents")
        );
        assert_eq!(
            owner_event(&Method::HEAD, "/v1/agents/{agent_id}/policy", true),
            Some("agent.policy.read")
        );
        assert_eq!(
            admin_event(&Method::HEAD, "/v1/admin/invitations", ok),
            Some("admin.invitation.listed")
        );
    }

    #[test]
    fn owner_routes_name_what_the_owner_did_and_refusals_are_one_event() {
        let cases = [
            (
                Method::GET,
                "/v1/agents/{agent_id}/policy",
                200,
                Some("agent.policy.read"),
            ),
            (
                Method::PUT,
                "/v1/agents/{agent_id}/policy",
                200,
                Some("agent.policy.changed"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/requests",
                200,
                Some("agent.requests.listed"),
            ),
            (
                Method::POST,
                "/v1/agents/{agent_id}/requests/{user_id}/approve",
                204,
                Some("agent.request.approved"),
            ),
            (
                Method::POST,
                "/v1/agents/{agent_id}/requests/{user_id}/decline",
                204,
                Some("agent.request.declined"),
            ),
            (
                Method::POST,
                "/v1/agents/{agent_id}/requests/{user_id}/block",
                204,
                Some("agent.request.blocked"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/contacts",
                200,
                Some("agent.contacts.listed"),
            ),
            (
                Method::DELETE,
                "/v1/agents/{agent_id}/contacts/{user_id}",
                204,
                Some("agent.contact.removed"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/stops",
                200,
                Some("agent.stops.listed"),
            ),
            (
                Method::PUT,
                "/v1/agents/{agent_id}/stops/{user_id}",
                204,
                Some("agent.chat.stopped"),
            ),
            (
                Method::DELETE,
                "/v1/agents/{agent_id}/stops/{user_id}",
                204,
                Some("agent.chat.allowed"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/conversations",
                200,
                Some("agent.view.conversations"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/conversations/{conversation_id}/messages",
                200,
                Some("agent.view.history"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/calls",
                200,
                Some("agent.view.calls"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/outgoing-policy",
                200,
                Some("agent.outgoing_policy.read"),
            ),
            (
                Method::PUT,
                "/v1/agents/{agent_id}/outgoing-policy",
                200,
                Some("agent.outgoing_policy.changed"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/inbound-policy",
                200,
                Some("agent.inbound_policy.read"),
            ),
            (
                Method::PUT,
                "/v1/agents/{agent_id}/inbound-policy",
                200,
                Some("agent.inbound_policy.changed"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/files-policy",
                200,
                Some("agent.files_policy.read"),
            ),
            (
                Method::PUT,
                "/v1/agents/{agent_id}/files-policy",
                200,
                Some("agent.files_policy.changed"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/outgoing",
                200,
                Some("agent.outgoing.listed"),
            ),
            (
                Method::POST,
                "/v1/agents/{agent_id}/outgoing/{action_id}/approve",
                200,
                Some("agent.outgoing.approved"),
            ),
            (
                Method::POST,
                "/v1/agents/{agent_id}/outgoing/{action_id}/decline",
                204,
                Some("agent.outgoing.declined"),
            ),
            (
                Method::POST,
                "/v1/agents/{agent_id}/outgoing/{action_id}/approve",
                404,
                Some("agent.owner.refused"),
            ),
            (
                Method::PUT,
                "/v1/agents/{agent_id}/outgoing-policy",
                400,
                Some("agent.owner.refused"),
            ),
            (Method::GET, "/v1/agents/{agent_id}/outgoing", 503, None),
            (
                Method::GET,
                "/v1/agents/{agent_id}/policy",
                404,
                Some("agent.owner.refused"),
            ),
            (
                Method::PUT,
                "/v1/agents/{agent_id}/policy",
                400,
                Some("agent.owner.refused"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/policy",
                401,
                Some("auth.token.refused"),
            ),
            (
                Method::GET,
                "/v1/agents/{agent_id}/calls",
                429,
                Some("auth.rate_limited"),
            ),
            (Method::GET, "/v1/agents/{agent_id}/calls", 503, None),
        ];
        for (method, route, status, expected) in cases {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(
                event(&method, route, status, None),
                expected,
                "{method} {route} {status}"
            );
        }
    }

    #[test]
    fn answers_are_classified_by_route_status_and_code() {
        let post = Method::POST;
        let cases = [
            (&post, "/v1/agents", 201, None, Some("auth.agent.reserved")),
            (
                &Method::PATCH,
                "/v1/agents/{agent_id}",
                204,
                None,
                Some("auth.agent.updated"),
            ),
            (
                &Method::DELETE,
                "/v1/agents/{agent_id}",
                204,
                None,
                Some("auth.agent.deleted"),
            ),
            (
                &post,
                "/v1/auth/entra",
                200,
                None,
                Some("auth.entra.success"),
            ),
            (
                &post,
                "/v1/auth/entra",
                401,
                Some("entra_token_invalid"),
                Some("auth.entra.failure"),
            ),
            (&post, "/v1/auth/entra", 400, Some("invalid"), None),
            (
                &post,
                "/v1/auth/entra",
                503,
                Some("entra_unavailable"),
                None,
            ),
            (
                &post,
                "/v1/auth/refresh",
                401,
                Some("session_expired"),
                Some("auth.refresh.refused"),
            ),
            (
                &post,
                "/v1/auth/login",
                200,
                None,
                Some("auth.login.success"),
            ),
            (
                &post,
                "/v1/auth/login",
                401,
                Some("invalid_credentials"),
                Some("auth.login.failure"),
            ),
            (
                &post,
                "/v1/auth/login",
                403,
                Some("email_not_verified"),
                Some("auth.login.failure"),
            ),
            (&post, "/v1/auth/login", 400, Some("invalid"), None),
            (
                &post,
                "/v1/auth/login",
                429,
                Some("rate_limited"),
                Some("auth.rate_limited"),
            ),
            (&post, "/v1/auth/login", 503, Some("unavailable"), None),
            (&post, "/v1/auth/refresh", 200, None, None),
            (
                &post,
                "/v1/auth/refresh",
                401,
                Some("unauthorized"),
                Some("auth.refresh.refused"),
            ),
            (
                &post,
                "/v1/auth/password/reset",
                200,
                None,
                Some("auth.password.reset"),
            ),
            (
                &post,
                "/v1/auth/password/reset",
                400,
                Some("link_expired"),
                Some("auth.link.invalid"),
            ),
            (
                &post,
                "/v1/auth/verify",
                400,
                Some("link_invalid"),
                Some("auth.link.invalid"),
            ),
            (
                &post,
                "/v1/devices",
                201,
                None,
                Some("auth.device.registered"),
            ),
            (
                &post,
                "/v1/devices",
                409,
                Some("too_many_devices"),
                Some("auth.device.limit"),
            ),
            (
                &Method::DELETE,
                "/v1/devices/{device_id}",
                204,
                None,
                Some("auth.device.revoked"),
            ),
            (
                &Method::GET,
                "/v1/users/me",
                401,
                Some("token_expired"),
                Some("auth.token.refused"),
            ),
            (&Method::GET, "/v1/users/me", 200, None, None),
            (
                &post,
                "/v1/templates",
                201,
                None,
                Some("auth.template.submitted"),
            ),
            (
                &post,
                "/v1/templates",
                409,
                Some("conflict"),
                Some("auth.template.refused"),
            ),
            (&post, "/v1/templates", 400, Some("invalid"), None),
            (
                &post,
                "/v1/templates",
                429,
                Some("rate_limited"),
                Some("auth.rate_limited"),
            ),
            (&Method::GET, "/v1/templates", 200, None, None),
            (&Method::GET, "/v1/calls", 200, None, None),
            (
                &Method::DELETE,
                "/v1/calls/{call_id}",
                204,
                None,
                Some("calls.history.hidden"),
            ),
            (
                &Method::DELETE,
                "/v1/calls/{call_id}",
                400,
                Some("invalid"),
                None,
            ),
            (
                &Method::GET,
                "/v1/templates",
                401,
                Some("unauthorized"),
                Some("auth.token.refused"),
            ),
            (
                &post,
                "/v1/auth/entra",
                403,
                Some("sign_in_not_permitted"),
                Some("auth.entra.failure"),
            ),
        ];
        for (method, route, status, code, expected) in cases {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(
                event(method, route, status, code),
                expected,
                "{method} {route} {status}"
            );
        }
    }

    /// The answer of `event` for `method route status code`.
    fn classify(
        method: &str,
        route: &str,
        status: u16,
        code: Option<&str>,
    ) -> Option<&'static str> {
        let method = Method::from_bytes(method.as_bytes()).unwrap();
        event(&method, route, StatusCode::from_u16(status).unwrap(), code)
    }

    #[test]
    fn every_event_rule_answers_as_before() {
        let cases = [
            ("POST", "/v1/auth/signup", 201, None, Some("auth.signup")),
            ("POST", "/v1/auth/signup", 400, Some("invalid"), None),
            (
                "POST",
                "/v1/auth/login",
                200,
                None,
                Some("auth.login.success"),
            ),
            (
                "POST",
                "/v1/auth/login",
                401,
                None,
                Some("auth.login.failure"),
            ),
            ("POST", "/v1/auth/login", 400, Some("invalid"), None),
            (
                "POST",
                "/v1/auth/entra",
                200,
                None,
                Some("auth.entra.success"),
            ),
            (
                "POST",
                "/v1/auth/entra",
                403,
                None,
                Some("auth.entra.failure"),
            ),
            ("POST", "/v1/auth/entra", 400, Some("invalid"), None),
            ("POST", "/v1/auth/refresh", 200, None, None),
            (
                "POST",
                "/v1/auth/refresh",
                400,
                None,
                Some("auth.refresh.refused"),
            ),
            (
                "POST",
                "/v1/auth/refresh",
                401,
                None,
                Some("auth.refresh.refused"),
            ),
            (
                "POST",
                "/v1/auth/verify",
                200,
                None,
                Some("auth.email.verified"),
            ),
            (
                "POST",
                "/v1/auth/verify",
                400,
                Some("link_expired"),
                Some("auth.link.invalid"),
            ),
            ("POST", "/v1/auth/verify", 400, Some("invalid"), None),
            (
                "POST",
                "/v1/auth/password/forgot",
                202,
                None,
                Some("auth.password.forgot"),
            ),
            (
                "POST",
                "/v1/auth/password/forgot",
                400,
                Some("link_invalid"),
                None,
            ),
            (
                "POST",
                "/v1/auth/password/reset",
                200,
                None,
                Some("auth.password.reset"),
            ),
            (
                "POST",
                "/v1/auth/password/reset",
                400,
                Some("link_invalid"),
                Some("auth.link.invalid"),
            ),
            (
                "POST",
                "/v1/devices",
                201,
                None,
                Some("auth.device.registered"),
            ),
            (
                "POST",
                "/v1/devices",
                409,
                Some("too_many_devices"),
                Some("auth.device.limit"),
            ),
            ("POST", "/v1/devices", 409, Some("conflict"), None),
            ("POST", "/v1/devices", 401, None, Some("auth.token.refused")),
            ("POST", "/v1/agents", 201, None, Some("auth.agent.reserved")),
            (
                "PATCH",
                "/v1/agents/{agent_id}",
                204,
                None,
                Some("auth.agent.updated"),
            ),
            (
                "DELETE",
                "/v1/agents/{agent_id}",
                204,
                None,
                Some("auth.agent.deleted"),
            ),
            ("GET", "/v1/agents", 200, None, None),
            ("GET", "/v1/agents", 401, None, Some("auth.agent.refused")),
            ("POST", "/v1/agents", 409, None, Some("auth.agent.refused")),
            (
                "PATCH",
                "/v1/agents/{agent_id}",
                404,
                None,
                Some("auth.agent.refused"),
            ),
            (
                "DELETE",
                "/v1/devices/{device_id}",
                204,
                None,
                Some("auth.device.revoked"),
            ),
            ("DELETE", "/v1/devices/{device_id}", 404, None, None),
            (
                "POST",
                "/v1/templates",
                201,
                None,
                Some("auth.template.submitted"),
            ),
            (
                "POST",
                "/v1/templates",
                409,
                None,
                Some("auth.template.refused"),
            ),
            ("POST", "/v1/templates", 400, None, None),
            (
                "DELETE",
                "/v1/calls/{call_id}",
                204,
                None,
                Some("calls.history.hidden"),
            ),
            ("GET", "/v1/calls/{call_id}", 204, None, None),
            ("GET", "/v1/users/me", 401, None, Some("auth.token.refused")),
            ("GET", "/v1/users/me", 403, None, None),
            (
                "POST",
                "/v1/auth/signup",
                429,
                None,
                Some("auth.rate_limited"),
            ),
            ("GET", "/v1/anything", 429, None, Some("auth.rate_limited")),
            ("POST", "/v1/auth/login", 503, None, None),
            ("GET", "/v1/users/me", 503, None, None),
        ];
        for (method, route, status, code, expected) in cases {
            let answer = classify(method, route, status, code);
            assert_eq!(answer, expected, "{method} {route} {status} {code:?}");
        }
        let agent = "/v1/agents/{agent_id}";
        let owner_cases = [
            ("GET", "/policy", "agent.policy.read"),
            ("PUT", "/policy", "agent.policy.changed"),
            ("GET", "/requests", "agent.requests.listed"),
            (
                "POST",
                "/requests/{user_id}/approve",
                "agent.request.approved",
            ),
            (
                "POST",
                "/requests/{user_id}/decline",
                "agent.request.declined",
            ),
            ("POST", "/requests/{user_id}/block", "agent.request.blocked"),
            ("GET", "/contacts", "agent.contacts.listed"),
            ("DELETE", "/contacts/{user_id}", "agent.contact.removed"),
            ("GET", "/stops", "agent.stops.listed"),
            ("PUT", "/stops/{user_id}", "agent.chat.stopped"),
            ("DELETE", "/stops/{user_id}", "agent.chat.allowed"),
            ("GET", "/conversations", "agent.view.conversations"),
            (
                "GET",
                "/conversations/{conversation_id}/messages",
                "agent.view.history",
            ),
            ("GET", "/calls", "agent.view.calls"),
            (
                "GET",
                "/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link",
                "agent.view.attachment_link",
            ),
            ("GET", "/outgoing-policy", "agent.outgoing_policy.read"),
            ("PUT", "/outgoing-policy", "agent.outgoing_policy.changed"),
            ("GET", "/inbound-policy", "agent.inbound_policy.read"),
            ("PUT", "/inbound-policy", "agent.inbound_policy.changed"),
            ("GET", "/files-policy", "agent.files_policy.read"),
            ("PUT", "/files-policy", "agent.files_policy.changed"),
            ("GET", "/outgoing", "agent.outgoing.listed"),
            (
                "POST",
                "/outgoing/{action_id}/approve",
                "agent.outgoing.approved",
            ),
            (
                "POST",
                "/outgoing/{action_id}/decline",
                "agent.outgoing.declined",
            ),
        ];
        assert_eq!(owner_cases.len(), 24, "one case for each owner route");
        for (method, suffix, expected) in owner_cases {
            let route = format!("{agent}{suffix}");
            assert_eq!(
                classify(method, &route, 200, None),
                Some(expected),
                "{method} {route}"
            );
            let refused = classify(method, &route, 404, Some("not_found"));
            assert_eq!(refused, Some("agent.owner.refused"), "{method} {route} 404");
            let signed_out = classify(method, &route, 401, None);
            assert_eq!(
                signed_out,
                Some("auth.token.refused"),
                "{method} {route} 401"
            );
        }
        assert_eq!(
            classify("DELETE", "/v1/agents/{agent_id}/policy", 405, None),
            None
        );
    }

    #[test]
    fn external_sign_ins_have_events_of_their_own() {
        let cases = [
            (200, None, Some("auth.external.success")),
            (401, Some("token_invalid"), Some("auth.external.failure")),
            (
                403,
                Some("sign_in_not_permitted"),
                Some("auth.external.failure"),
            ),
            (404, Some("device_not_found"), Some("auth.external.failure")),
            (400, None, None),
            (400, Some("invalid"), None),
            (503, Some("identity_unavailable"), None),
            (429, Some("rate_limited"), Some("auth.rate_limited")),
        ];
        for (status, code, expected) in cases {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(external_event(status, code), expected, "{status} {code:?}");
        }
    }

    #[test]
    fn agent_key_sign_ins_have_events_of_their_own() {
        let (success, failure) = ("auth.agent-key.success", "auth.agent-key.failure");
        let cases = [
            (200, None, Some(success)),
            (401, Some("token_invalid"), Some(failure)),
            (403, Some("sign_in_not_permitted"), Some(failure)),
            (409, Some("identity_in_use"), Some(failure)),
            (400, Some("enrollment_invalid"), Some(failure)),
            (400, Some("invalid"), None),
            (503, Some("identity_unavailable"), None),
            (429, Some("rate_limited"), Some("auth.rate_limited")),
        ];
        for (status, code, expected) in cases {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(
                sign_in_event(status, code, success, failure),
                expected,
                "{status} {code:?}"
            );
        }
    }
}
