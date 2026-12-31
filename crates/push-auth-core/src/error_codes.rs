//! The codes of [`AuthError`], one family of errors per function, so no single `match`
//! grows past the complexity limit. Each variant belongs to exactly one family;
//! `AuthError::code` asks the families in turn.

use crate::error::AuthError;

/// Signing in: credentials, identity tokens, links and the admission.
pub(crate) fn sign_in_code(error: &AuthError) -> Option<&'static str> {
    let code = match error {
        AuthError::InvalidCredentials => "invalid_credentials",
        AuthError::EmailNotVerified => "email_not_verified",
        AuthError::LinkInvalid => "link_invalid",
        AuthError::LinkExpired => "link_expired",
        AuthError::EntraTokenInvalid => "entra_token_invalid",
        AuthError::TokenInvalid => "token_invalid",
        AuthError::SignInNotPermitted => "sign_in_not_permitted",
        AuthError::InvitationRequired => "invitation_required",
        AuthError::InvitationInvalid => "invitation_invalid",
        _ => return None,
    };
    Some(code)
}

/// Accounts, sessions and devices.
pub(crate) fn account_code(error: &AuthError) -> Option<&'static str> {
    let code = match error {
        AuthError::Invalid(_) => "invalid",
        AuthError::HandleTaken => "handle_taken",
        AuthError::Unauthorized => "unauthorized",
        AuthError::TokenExpired => "token_expired",
        AuthError::SessionExpired => "session_expired",
        AuthError::TooManyDevices => "too_many_devices",
        AuthError::DeviceNotFound => "device_not_found",
        AuthError::UserNotFound => "user_not_found",
        AuthError::IdentityInUse => "identity_in_use",
        _ => return None,
    };
    Some(code)
}

/// Agents, their owner routes and message templates.
pub(crate) fn content_code(error: &AuthError) -> Option<&'static str> {
    let code = match error {
        AuthError::AgentNotFound => "agent_not_found",
        AuthError::TooManyAgents { .. } => "too_many_agents",
        AuthError::EnrollmentNotPermitted => "enrollment_not_permitted",
        AuthError::EnrollmentInvalid => "enrollment_invalid",
        AuthError::TemplateInvalid(_) => "invalid",
        AuthError::TemplateConflict(_) => "conflict",
        AuthError::TemplateNotFound | AuthError::NotFound => "not_found",
        AuthError::OwnerContact => "owner_contact",
        _ => return None,
    };
    Some(code)
}

/// Computers that a person connected.
pub(crate) fn computer_code(error: &AuthError) -> Option<&'static str> {
    let code = match error {
        AuthError::TooManyComputers { .. } => "too_many_computers",
        AuthError::ComputerNotConnected => "not_connected",
        AuthError::ApprovalNeeded => "approval_needed",
        AuthError::ComputerDisconnected => "computer_disconnected",
        AuthError::ComputerExpired => "computer_expired",
        AuthError::OwnerSignInNeeded => "owner_sign_in_needed",
        AuthError::SessionLimit => "session_limit",
        _ => return None,
    };
    Some(code)
}

/// Browser sessions, the service itself and the services it calls: limits and outages.
pub(crate) fn service_code(error: &AuthError) -> Option<&'static str> {
    let code = match error {
        AuthError::NoSession => "no_session",
        AuthError::ForbiddenOrigin => "forbidden_origin",
        AuthError::BrowserSessionsDisabled => "browser_sessions_disabled",
        AuthError::RateLimited { .. } => "rate_limited",
        AuthError::Unavailable => "unavailable",
        AuthError::EntraUnavailable => "entra_unavailable",
        AuthError::IdentityUnavailable => "identity_unavailable",
        AuthError::TurnUnavailable => "turn_unavailable",
        _ => return None,
    };
    Some(code)
}
