//! The errors of the auth service, each with the HTTP status and code the API answers.

use crate::error_codes::{account_code, computer_code, content_code, service_code, sign_in_code};
use crate::rules::Invalid;

/// Why an auth operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    #[error("{}: {}", .0.field, .0.reason)]
    Invalid(Invalid),
    #[error("this handle is taken")]
    HandleTaken,
    #[error("wrong email or password")]
    InvalidCredentials,
    #[error("the email address is not verified yet")]
    EmailNotVerified,
    #[error("this link is not valid")]
    LinkInvalid,
    #[error("this link has expired")]
    LinkExpired,
    #[error("sign in again")]
    Unauthorized,
    #[error("the access token has expired")]
    TokenExpired,
    #[error("the account already has the most active devices allowed")]
    TooManyDevices,
    #[error("no such device")]
    DeviceNotFound,
    #[error("no such user")]
    UserNotFound,
    #[error("no such agent")]
    AgentNotFound,
    #[error("the owner has {count} agents; the limit is {limit}")]
    TooManyAgents { limit: u32, count: i64 },
    #[error("a person may connect {limit} computers; disconnect one first")]
    TooManyComputers { limit: u16 },
    #[error("this computer is not connected")]
    ComputerNotConnected,
    #[error("the owner of the code must approve this computer first")]
    ApprovalNeeded,
    #[error("this computer was disconnected; connect it again")]
    ComputerDisconnected,
    #[error("this computer was not used for too long; connect it again")]
    ComputerExpired,
    #[error("the owner of this computer must sign in again")]
    OwnerSignInNeeded,
    #[error("there are too many sessions, or too many new ones in this hour")]
    SessionLimit,
    #[error(
        "agent enrollment is not permitted; a human owner and an unambiguous allowed tenant are required"
    )]
    EnrollmentNotPermitted,
    #[error("the enrollment code is invalid, expired or already used")]
    EnrollmentInvalid,
    #[error("this app identity is already bound to an account")]
    IdentityInUse,
    #[error("the Microsoft Entra ID token is not accepted")]
    EntraTokenInvalid,
    #[error("Microsoft Entra ID cannot be reached to check the token; try again")]
    EntraUnavailable,
    /// A token another identity provider issued is not accepted (spec 2026-10-19
    /// pluggable identity, D9); Entra ID's is `EntraTokenInvalid`.
    #[error("the identity token is not accepted")]
    TokenInvalid,
    #[error("the identity provider cannot check the token now; try again")]
    IdentityUnavailable,
    /// The admission refused an authenticated user (spec D4).
    #[error("this account may not sign in here")]
    SignInNotPermitted,
    #[error("the session has reached its maximum age; sign in again")]
    SessionExpired,
    /// A renewal of a browser session came without its cookie.
    #[error("there is no session; sign in")]
    NoSession,
    /// A route that reads the session cookie was called without the header `X-Push-Session`,
    /// or from another site.
    #[error("this request must come from the app's own page")]
    ForbiddenOrigin,
    #[error("browser sessions are not offered here")]
    BrowserSessionsDisabled,
    #[error("too many requests; try again in {retry_after_s} s")]
    RateLimited { retry_after_s: u64 },
    /// message-svc refused a template definition, ref or review input; its message says
    /// which rule failed (spec 2026-10-26 rich message templates).
    #[error("{0}")]
    TemplateInvalid(String),
    #[error("no such template")]
    TemplateNotFound,
    /// The ref exists, the status does not allow the review, the publisher belongs to
    /// another account or too many submissions are pending; message-svc's message says
    /// which.
    #[error("{0}")]
    TemplateConflict(String),
    /// Not found, or not the caller's: the owner routes of an agent (spec 2026-11-06 agent
    /// connections) answer this to everyone but the owner.
    #[error("not found")]
    NotFound,
    /// The owner's own contact with their agent cannot be changed through the owner routes.
    #[error("the owner's contact with the agent cannot be changed")]
    OwnerContact,
    /// The join policy is `invite` and the new account named no invitation.
    #[error("an invitation is required to join")]
    InvitationRequired,
    /// The invitation is unknown, used, expired or revoked; one message for every cause.
    #[error("this invitation cannot be used")]
    InvitationInvalid,
    #[error("the service is unavailable; try again")]
    Unavailable,
    /// No usable TURN servers: none configured, or the provider failed (spec 2026-11-03
    /// voice calls §8). Clients may call without a relay or try again later.
    #[error("call relays (TURN) are not available now; try again later")]
    TurnUnavailable,
}

impl AuthError {
    /// The stable, machine-readable code clients switch on: the answer of the first
    /// family that knows the variant. Every variant is in one family; a variant in none
    /// would answer `unavailable`.
    pub fn code(&self) -> &'static str {
        [
            sign_in_code,
            account_code,
            content_code,
            computer_code,
            service_code,
        ]
        .iter()
        .find_map(|family| family(self))
        .unwrap_or("unavailable")
    }

    /// The HTTP status of the answer.
    pub fn status(&self) -> u16 {
        match self {
            Self::Invalid(_)
            | Self::LinkInvalid
            | Self::LinkExpired
            | Self::EnrollmentInvalid
            | Self::OwnerContact
            | Self::BrowserSessionsDisabled
            | Self::TemplateInvalid(_) => 400,
            Self::InvalidCredentials
            | Self::Unauthorized
            | Self::TokenExpired
            | Self::EntraTokenInvalid
            | Self::TokenInvalid
            | Self::NoSession
            | Self::SessionExpired => 401,
            Self::EmailNotVerified
            | Self::SignInNotPermitted
            | Self::EnrollmentNotPermitted
            | Self::InvitationRequired
            | Self::InvitationInvalid
            | Self::ComputerNotConnected
            | Self::ApprovalNeeded
            | Self::ComputerDisconnected
            | Self::ComputerExpired
            | Self::OwnerSignInNeeded
            | Self::ForbiddenOrigin => 403,
            Self::DeviceNotFound
            | Self::UserNotFound
            | Self::AgentNotFound
            | Self::NotFound
            | Self::TemplateNotFound => 404,
            Self::HandleTaken
            | Self::TooManyDevices
            | Self::TooManyAgents { .. }
            | Self::TooManyComputers { .. }
            | Self::SessionLimit
            | Self::IdentityInUse
            | Self::TemplateConflict(_) => 409,
            Self::RateLimited { .. } => 429,
            Self::Unavailable
            | Self::EntraUnavailable
            | Self::IdentityUnavailable
            | Self::TurnUnavailable => 503,
        }
    }

    /// Whether the same request may succeed later without changes.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. }
                | Self::Unavailable
                | Self::EntraUnavailable
                | Self::IdentityUnavailable
                | Self::TurnUnavailable
        )
    }
}

impl From<Invalid> for AuthError {
    fn from(invalid: Invalid) -> Self {
        Self::Invalid(invalid)
    }
}

impl From<sqlx::Error> for AuthError {
    /// A database failure, logged here without parameters (they may hold an email).
    fn from(error: sqlx::Error) -> Self {
        let code = error
            .as_database_error()
            .and_then(|database| database.code())
            .map(|code| code.into_owned());
        tracing::error!(%error, code = ?code, "database error");
        Self::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::AuthError;
    use crate::error_codes::{
        account_code, computer_code, content_code, service_code, sign_in_code,
    };
    use crate::rules::Invalid;

    /// Every variant with the code it answers today.
    fn every_variant() -> [(AuthError, &'static str); 42] {
        let invalid = Invalid {
            field: "body",
            reason: "bad",
        };
        [
            (AuthError::Invalid(invalid), "invalid"),
            (AuthError::HandleTaken, "handle_taken"),
            (AuthError::InvalidCredentials, "invalid_credentials"),
            (AuthError::EmailNotVerified, "email_not_verified"),
            (AuthError::LinkInvalid, "link_invalid"),
            (AuthError::LinkExpired, "link_expired"),
            (AuthError::Unauthorized, "unauthorized"),
            (AuthError::TokenExpired, "token_expired"),
            (AuthError::TooManyDevices, "too_many_devices"),
            (AuthError::DeviceNotFound, "device_not_found"),
            (AuthError::UserNotFound, "user_not_found"),
            (AuthError::AgentNotFound, "agent_not_found"),
            (
                AuthError::TooManyAgents { limit: 2, count: 3 },
                "too_many_agents",
            ),
            (
                AuthError::TooManyComputers { limit: 10 },
                "too_many_computers",
            ),
            (AuthError::ComputerNotConnected, "not_connected"),
            (AuthError::ApprovalNeeded, "approval_needed"),
            (AuthError::ComputerDisconnected, "computer_disconnected"),
            (AuthError::ComputerExpired, "computer_expired"),
            (AuthError::OwnerSignInNeeded, "owner_sign_in_needed"),
            (AuthError::SessionLimit, "session_limit"),
            (
                AuthError::EnrollmentNotPermitted,
                "enrollment_not_permitted",
            ),
            (AuthError::EnrollmentInvalid, "enrollment_invalid"),
            (AuthError::IdentityInUse, "identity_in_use"),
            (AuthError::EntraTokenInvalid, "entra_token_invalid"),
            (AuthError::EntraUnavailable, "entra_unavailable"),
            (AuthError::TokenInvalid, "token_invalid"),
            (AuthError::IdentityUnavailable, "identity_unavailable"),
            (AuthError::SignInNotPermitted, "sign_in_not_permitted"),
            (AuthError::SessionExpired, "session_expired"),
            (AuthError::NoSession, "no_session"),
            (AuthError::ForbiddenOrigin, "forbidden_origin"),
            (
                AuthError::BrowserSessionsDisabled,
                "browser_sessions_disabled",
            ),
            (AuthError::RateLimited { retry_after_s: 5 }, "rate_limited"),
            (AuthError::TemplateInvalid("bad".to_owned()), "invalid"),
            (AuthError::TemplateNotFound, "not_found"),
            (AuthError::TemplateConflict("taken".to_owned()), "conflict"),
            (AuthError::NotFound, "not_found"),
            (AuthError::OwnerContact, "owner_contact"),
            (AuthError::Unavailable, "unavailable"),
            (AuthError::TurnUnavailable, "turn_unavailable"),
            (AuthError::InvitationRequired, "invitation_required"),
            (AuthError::InvitationInvalid, "invitation_invalid"),
        ]
    }

    #[test]
    fn every_variant_keeps_its_code() {
        for (error, code) in every_variant() {
            assert_eq!(error.code(), code, "{error:?}");
        }
    }

    #[test]
    fn invitation_errors_are_403_not_retryable_and_name_no_cause() {
        for (error, code) in [
            (AuthError::InvitationRequired, "invitation_required"),
            (AuthError::InvitationInvalid, "invitation_invalid"),
        ] {
            assert_eq!(error.code(), code);
            assert_eq!(error.status(), 403);
            assert!(!error.retryable());
        }
        assert_eq!(
            AuthError::InvitationRequired.to_string(),
            "an invitation is required to join"
        );
        assert_eq!(
            AuthError::InvitationInvalid.to_string(),
            "this invitation cannot be used"
        );
    }

    #[test]
    fn a_database_failure_is_a_retryable_unavailable() {
        let error = AuthError::from(sqlx::Error::PoolTimedOut);
        assert_eq!(error, AuthError::Unavailable);
        assert_eq!((error.status(), error.retryable()), (503, true));
    }

    #[test]
    fn every_variant_is_in_exactly_one_family() {
        let families = [
            sign_in_code,
            account_code,
            content_code,
            computer_code,
            service_code,
        ];
        for (error, _) in every_variant() {
            let answers = families.iter().filter_map(|family| family(&error)).count();
            assert_eq!(answers, 1, "{error:?}");
        }
    }
}
