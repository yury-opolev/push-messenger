//! The tables behind the security events of [`crate::audit`]: which answer of which route
//! is which event. In a table, adding a route adds rows, not a branch.

use axum::http::{Method, StatusCode};

/// When a rule applies to an answer.
#[derive(Debug, Clone, Copy)]
pub(crate) enum When {
    /// A success (2xx).
    Ok,
    /// Anything but a success.
    Failed,
    /// Anything but 400: malformed bodies are not audited.
    NotBadRequest,
    /// A bad or expired link.
    BadLink,
    /// 409.
    Conflict,
    /// The answer carries this error code.
    Code(&'static str),
    /// 401.
    Unauthorized,
}

impl When {
    /// Whether an answer with `status` and `code` meets this condition.
    pub(crate) fn holds(self, status: StatusCode, code: Option<&str>) -> bool {
        match self {
            Self::Ok => status.is_success(),
            Self::Failed => !status.is_success(),
            Self::NotBadRequest => status != StatusCode::BAD_REQUEST,
            Self::BadLink => matches!(code, Some("link_invalid" | "link_expired")),
            Self::Conflict => status == StatusCode::CONFLICT,
            Self::Code(wanted) => code == Some(wanted),
            Self::Unauthorized => status == StatusCode::UNAUTHORIZED,
        }
    }
}

/// One rule: answers of `method` (any if `None`) on `route` that meet `when` are
/// `event`; `None` means the answer is not audited.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EventRule {
    pub method: Option<&'static str>,
    pub route: &'static str,
    pub when: When,
    pub event: Option<&'static str>,
}

const POST: Option<&str> = Some("POST");
const PATCH: Option<&str> = Some("PATCH");
const DELETE: Option<&str> = Some("DELETE");
const ANY: Option<&str> = None;

/// The events of the public API's answers, other than the owner routes; the first rule
/// that matches wins.
pub(crate) const EVENT_RULES: &[EventRule] = &[
    EventRule {
        method: POST,
        route: "/v1/auth/signup",
        when: When::Ok,
        event: Some("auth.signup"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/login",
        when: When::Ok,
        event: Some("auth.login.success"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/login",
        when: When::NotBadRequest,
        event: Some("auth.login.failure"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/entra",
        when: When::Ok,
        event: Some("auth.entra.success"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/entra",
        when: When::NotBadRequest,
        event: Some("auth.entra.failure"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/refresh",
        when: When::Ok,
        event: None,
    },
    EventRule {
        method: POST,
        route: "/v1/auth/refresh",
        when: When::Failed,
        event: Some("auth.refresh.refused"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/session/renew",
        when: When::Ok,
        event: None,
    },
    // A page also asks before the first sign-in.
    EventRule {
        method: POST,
        route: "/v1/auth/session/renew",
        when: When::Code("no_session"),
        event: None,
    },
    EventRule {
        method: POST,
        route: "/v1/auth/session/renew",
        when: When::Failed,
        event: Some("auth.refresh.refused"),
    },
    EventRule {
        method: DELETE,
        route: "/v1/auth/session",
        when: When::Ok,
        event: Some("auth.device.revoked"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/verify",
        when: When::Ok,
        event: Some("auth.email.verified"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/password/forgot",
        when: When::Ok,
        event: Some("auth.password.forgot"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/password/reset",
        when: When::Ok,
        event: Some("auth.password.reset"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/verify",
        when: When::BadLink,
        event: Some("auth.link.invalid"),
    },
    EventRule {
        method: POST,
        route: "/v1/auth/password/reset",
        when: When::BadLink,
        event: Some("auth.link.invalid"),
    },
    EventRule {
        method: POST,
        route: "/v1/devices",
        when: When::Ok,
        event: Some("auth.device.registered"),
    },
    EventRule {
        method: POST,
        route: "/v1/agents",
        when: When::Ok,
        event: Some("auth.agent.reserved"),
    },
    EventRule {
        method: PATCH,
        route: "/v1/agents/{agent_id}",
        when: When::Ok,
        event: Some("auth.agent.updated"),
    },
    EventRule {
        method: DELETE,
        route: "/v1/agents/{agent_id}",
        when: When::Ok,
        event: Some("auth.agent.deleted"),
    },
    EventRule {
        method: ANY,
        route: "/v1/agents",
        when: When::Failed,
        event: Some("auth.agent.refused"),
    },
    EventRule {
        method: ANY,
        route: "/v1/agents/{agent_id}",
        when: When::Failed,
        event: Some("auth.agent.refused"),
    },
    EventRule {
        method: POST,
        route: "/v1/devices",
        when: When::Code("too_many_devices"),
        event: Some("auth.device.limit"),
    },
    EventRule {
        method: DELETE,
        route: "/v1/devices/{device_id}",
        when: When::Ok,
        event: Some("auth.device.revoked"),
    },
    EventRule {
        method: POST,
        route: "/v1/templates",
        when: When::Ok,
        event: Some("auth.template.submitted"),
    },
    EventRule {
        method: POST,
        route: "/v1/templates",
        when: When::Conflict,
        event: Some("auth.template.refused"),
    },
    EventRule {
        method: DELETE,
        route: "/v1/calls/{call_id}",
        when: When::Ok,
        event: Some("calls.history.hidden"),
    },
    EventRule {
        method: POST,
        route: "/v1/computers/grants",
        when: When::Ok,
        event: Some("auth.computer.granted"),
    },
    EventRule {
        method: POST,
        route: "/v1/computers/codes",
        when: When::Ok,
        event: Some("auth.computer.granted"),
    },
    // The check of the assertion has logged these, with the reason.
    EventRule {
        method: POST,
        route: "/v1/computers",
        when: When::Code("token_invalid"),
        event: None,
    },
    EventRule {
        method: POST,
        route: "/v1/computers/disconnect",
        when: When::Code("token_invalid"),
        event: None,
    },
    EventRule {
        method: POST,
        route: "/v1/computers/status",
        when: When::Code("token_invalid"),
        event: None,
    },
    // The computer waits now; that is logged where it is stored.
    EventRule {
        method: POST,
        route: "/v1/computers",
        when: When::Code("approval_needed"),
        event: None,
    },
    EventRule {
        method: POST,
        route: "/v1/computers",
        when: When::Code("enrollment_invalid"),
        event: Some("auth.computer.refused"),
    },
    EventRule {
        method: POST,
        route: "/v1/computers",
        when: When::Code("identity_in_use"),
        event: Some("auth.computer.refused"),
    },
    EventRule {
        method: POST,
        route: "/v1/computers",
        when: When::Code("too_many_computers"),
        event: Some("auth.computer.refused"),
    },
    // A new agent is logged where it is made; a session that signs in again is no event.
    EventRule {
        method: POST,
        route: "/v1/computers/sessions",
        when: When::Ok,
        event: None,
    },
    EventRule {
        method: POST,
        route: "/v1/computers/sessions",
        when: When::Code("token_invalid"),
        event: None,
    },
    EventRule {
        method: POST,
        route: "/v1/computers/sessions",
        when: When::NotBadRequest,
        event: Some("auth.computer.refused"),
    },
    EventRule {
        method: PATCH,
        route: "/v1/computers/{computer_id}",
        when: When::Ok,
        event: Some("auth.computer.renamed"),
    },
];

/// The owner routes of an agent (spec 2026-11-06 agent connections D11; spec 2026-11-09
/// proactive agents D14): `(method, route, event)`, the event of a success.
pub(crate) const OWNER_EVENTS: &[(&str, &str, &str)] = &[
    ("GET", "/v1/agents/{agent_id}/policy", "agent.policy.read"),
    (
        "PUT",
        "/v1/agents/{agent_id}/policy",
        "agent.policy.changed",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/requests",
        "agent.requests.listed",
    ),
    (
        "POST",
        "/v1/agents/{agent_id}/requests/{user_id}/approve",
        "agent.request.approved",
    ),
    (
        "POST",
        "/v1/agents/{agent_id}/requests/{user_id}/decline",
        "agent.request.declined",
    ),
    (
        "POST",
        "/v1/agents/{agent_id}/requests/{user_id}/block",
        "agent.request.blocked",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/contacts",
        "agent.contacts.listed",
    ),
    (
        "DELETE",
        "/v1/agents/{agent_id}/contacts/{user_id}",
        "agent.contact.removed",
    ),
    ("GET", "/v1/agents/{agent_id}/stops", "agent.stops.listed"),
    (
        "PUT",
        "/v1/agents/{agent_id}/stops/{user_id}",
        "agent.chat.stopped",
    ),
    (
        "DELETE",
        "/v1/agents/{agent_id}/stops/{user_id}",
        "agent.chat.allowed",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/conversations",
        "agent.view.conversations",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/conversations/{conversation_id}/messages",
        "agent.view.history",
    ),
    ("GET", "/v1/agents/{agent_id}/calls", "agent.view.calls"),
    (
        "GET",
        "/v1/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link",
        "agent.view.attachment_link",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/outgoing-policy",
        "agent.outgoing_policy.read",
    ),
    (
        "PUT",
        "/v1/agents/{agent_id}/outgoing-policy",
        "agent.outgoing_policy.changed",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/inbound-policy",
        "agent.inbound_policy.read",
    ),
    (
        "PUT",
        "/v1/agents/{agent_id}/inbound-policy",
        "agent.inbound_policy.changed",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/files-policy",
        "agent.files_policy.read",
    ),
    (
        "PUT",
        "/v1/agents/{agent_id}/files-policy",
        "agent.files_policy.changed",
    ),
    (
        "GET",
        "/v1/agents/{agent_id}/outgoing",
        "agent.outgoing.listed",
    ),
    (
        "POST",
        "/v1/agents/{agent_id}/outgoing/{action_id}/approve",
        "agent.outgoing.approved",
    ),
    (
        "POST",
        "/v1/agents/{agent_id}/outgoing/{action_id}/decline",
        "agent.outgoing.declined",
    ),
];

/// The admin routes of the public listener (spec 2026-12-18 invitations and admins, 7.5 and
/// 7.8): `(method, route, event)`, the event of a success.
pub(crate) const ADMIN_EVENTS: &[(&str, &str, &str)] = &[
    ("POST", "/v1/admin/invitations", "admin.invitation.created"),
    ("GET", "/v1/admin/invitations", "admin.invitation.listed"),
    (
        "POST",
        "/v1/admin/invitations/{invitation_id}/revoke",
        "admin.invitation.revoked",
    ),
    ("GET", "/v1/admin/agents", "admin.view.agents"),
    (
        "DELETE",
        "/v1/admin/agents/{agent_id}",
        "admin.agent.deleted",
    ),
    (
        "GET",
        "/v1/admin/agents/{agent_id}/conversations",
        "admin.view.conversations",
    ),
    (
        "GET",
        "/v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages",
        "admin.view.history",
    ),
    (
        "GET",
        "/v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link",
        "admin.view.attachment_link",
    ),
    (
        "GET",
        "/v1/admin/agents/{agent_id}/calls",
        "admin.view.calls",
    ),
];

/// The event of the first rule in `rules` that matches the answer: `Some(event)`, where
/// `event` is `None` for an answer the rule keeps out of the log; `None` if no rule
/// matches.
pub(crate) fn find_event(
    rules: &[EventRule],
    method: &Method,
    route: &str,
    status: StatusCode,
    code: Option<&str>,
) -> Option<Option<&'static str>> {
    rules
        .iter()
        .find(|rule| {
            rule.method.is_none_or(|wanted| wanted == method.as_str())
                && rule.route == route
                && rule.when.holds(status, code)
        })
        .map(|rule| rule.event)
}

/// `auth.join.refused` for an answer that refuses a new person for want of a usable
/// invitation, whichever route gave it: only sign-in and sign-up answer with these codes.
pub(crate) fn join_event(status: StatusCode, code: Option<&str>) -> Option<&'static str> {
    let refused = status == StatusCode::FORBIDDEN
        && matches!(code, Some("invitation_required" | "invitation_invalid"));
    refused.then_some("auth.join.refused")
}

/// The method a route is looked up by: HEAD runs through the GET handler, so it is GET.
fn routed_method(method: &Method) -> &str {
    if method == Method::HEAD {
        "GET"
    } else {
        method.as_str()
    }
}

/// The event of an answer of an agent's owner route, if `route` is one: what the owner did,
/// or `agent.owner.refused` (a stranger probing, a missing request).
pub(crate) fn owner_event(method: &Method, route: &str, ok: bool) -> Option<&'static str> {
    let (_, _, action) = OWNER_EVENTS.iter().find(|(wanted, owner_route, _)| {
        *wanted == routed_method(method) && *owner_route == route
    })?;
    Some(if ok { action } else { "agent.owner.refused" })
}

/// The event of an admin route that reads (`admin.view.*`) or deletes (`admin.agent.*`),
/// whatever the answer was: what an admitted admin tried. None for any other route, the
/// invitation routes included.
pub(crate) fn admin_view_event(method: &Method, route: &str) -> Option<&'static str> {
    ADMIN_EVENTS
        .iter()
        .find(|(wanted, admin_route, _)| *wanted == routed_method(method) && *admin_route == route)
        .map(|(_, _, action)| *action)
        .filter(|action| action.starts_with("admin.view.") || action.starts_with("admin.agent."))
}

/// The event of an answer of an admin route, if `route` is one: what the admin did, or
/// `admin.refused` for a 404, which is what everyone but an admin gets (so probing shows).
/// Other failures (a bad query) are no event. This knows only the answer: for an admitted
/// admin, `crate::audit::admitted_view_event` comes first and names every view, a failed one
/// too.
pub(crate) fn admin_event(
    method: &Method,
    route: &str,
    status: StatusCode,
) -> Option<&'static str> {
    let (_, _, action) = ADMIN_EVENTS.iter().find(|(wanted, admin_route, _)| {
        *wanted == routed_method(method) && *admin_route == route
    })?;
    if status.is_success() {
        Some(action)
    } else {
        (status == StatusCode::NOT_FOUND).then_some("admin.refused")
    }
}
