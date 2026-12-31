//! Pluggable identity (spec 2026-10-19 pluggable identity, D2 to D5): who vouches for a
//! user ([`Authenticator`]) and who may sign in ([`Admission`]). The built-in Microsoft
//! Entra ID check ([`crate::entra::EntraSignIn`]) is one authenticator; a binary of one's
//! own passes others to [`crate::serve_with`]. Tokens, subjects, names and email
//! addresses are never logged.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value};

use crate::error::AuthError;

mod middleware;

pub(crate) use middleware::{IdentityState, identify};

/// The provider id of the built-in Microsoft Entra ID check.
pub const ENTRA_PROVIDER: &str = "entra";
/// The opt-in, non-provisioning Entra service-principal provider.
pub const ENTRA_APP_PROVIDER: &str = "entra-app";
/// The opt-in, non-provisioning agent key-pair provider (spec 2026-10-26).
pub const AGENT_KEY_PROVIDER: &str = "agent-key";
/// The sign-in route of [`AGENT_KEY_PROVIDER`].
pub(crate) const AGENT_KEY_ROUTE: &str = "/v1/auth/agent-key";
/// The providers whose identities only an owner's enrollment binds: never a human, and
/// never created on a first sign-in.
pub const AGENT_PROVIDERS: &[&str] = &[ENTRA_APP_PROVIDER, AGENT_KEY_PROVIDER];

/// The longest session an authenticator may grant: 30 days, as for Entra ID.
pub const MAX_SESSION_LIMIT: Duration = Duration::from_secs(720 * 3600);

/// Provider ids that are routes of their own under `/v1/auth/`.
pub(crate) const RESERVED_PROVIDER_IDS: &[&str] = &[
    "signup", "verify", "login", "password", "refresh", "session", "jwks",
];

/// The longest issuer the account store keeps, in characters.
pub const MAX_ISSUER_CHARS: usize = 256;
/// The longest subject the account store keeps, in characters.
pub const MAX_SUBJECT_CHARS: usize = 128;

/// A user an [`Authenticator`] vouches for. Accounts are found by `(provider, issuer,
/// subject)`, never by the address. `Debug` shows the provider and the issuer only.
#[derive(Clone, PartialEq)]
pub struct Principal {
    /// The authenticator's provider id ([`is_provider_id`]), e.g. `entra`.
    pub provider: String,
    /// The stable key of the issuer (Entra ID: the tenant id, a lower-case GUID); 1 to 256
    /// characters.
    pub issuer: String,
    /// The user's immutable id at that issuer (Entra ID: `oid`); 1 to 128 characters.
    pub subject: String,
    /// A display-name suggestion for a new account; informational.
    pub name: Option<String>,
    /// The user's address; informational, shown to its owner only, never used to find an
    /// account.
    pub email: Option<String>,
    /// Every verified claim of the token, for an [`Admission`] to decide on. A configured
    /// OpenID provider's `email` is left out when that provider did not verify it. `iat`, in
    /// seconds, says when the token was issued: after a sign-out everywhere, a person's token
    /// without it, or with an earlier one, is refused.
    pub claims: Map<String, Value>,
}

impl fmt::Debug for Principal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Principal")
            .field("provider", &self.provider)
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

/// What an authenticator may know of the sign-in request besides its token (for an
/// external token validator, say). Every field is optional. More fields may come: outside
/// this crate, build it with `RequestMeta::default()` and set the fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RequestMeta {
    /// The public URL of the sign-in route as the client called it, without a query.
    pub original_uri: Option<String>,
    /// The request's HTTP method, e.g. `POST`.
    pub method: Option<String>,
    /// The client's address, as the rate limits see it.
    pub client_ip: Option<IpAddr>,
    /// This sign-in attempt's id, fresh for each attempt; set only when an external token
    /// validator checks the route's tokens. It is sent in the correlation header, when
    /// enabled, and always logged on refusals in validator mode.
    pub request_id: Option<String>,
}

/// Why an authenticator gave no principal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthenticationError {
    /// The token is not acceptable; the reason goes to the security log only.
    #[error("the token is refused ({0})")]
    Rejected(&'static str),
    /// The provider cannot check tokens now (its keys cannot be fetched, …). The text
    /// must not hold the token or its claims.
    #[error("the identity provider is unavailable: {0}")]
    Unavailable(String),
}

/// Checks a token and names its user (spec D3). An implementation must check the
/// signature and its algorithm, the issuer, the audience (this API), the lifetime and that
/// the token has the provider's required identity type (delegated user for `entra`,
/// app-only for the explicitly enabled `entra-app`, a key-pair assertion of an enrolled
/// agent for the explicitly enabled `agent-key`); it must name a stable, immutable subject, and
/// never log the token or its claims.
#[async_trait]
pub trait Authenticator: Send + Sync + fmt::Debug {
    /// The provider id ([`is_provider_id`]): the route is `/v1/auth/{provider}`.
    fn provider(&self) -> &str;
    /// How long a device signed in through it stays signed in: 1 s to 720 h.
    fn max_session(&self) -> Duration;
    /// The user `token` names, if it is acceptable.
    async fn authenticate(&self, token: &str) -> Result<Principal, AuthenticationError>;
    /// As [`Authenticator::authenticate`], knowing the sign-in request's `meta`; the
    /// identity middleware calls this one. By default it ignores `meta`.
    async fn authenticate_with(
        &self,
        token: &str,
        meta: &RequestMeta,
    ) -> Result<Principal, AuthenticationError> {
        let _ = meta;
        self.authenticate(token).await
    }
    /// Prepares at start-up (fetches keys, …); failures are logged, never fatal.
    async fn warm(&self) {}
}

/// Whether a principal may sign in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionDecision {
    Admit,
    /// Answered 403 `sign_in_not_permitted`; no account is found or created.
    Refuse,
    /// The decision cannot be made now: answered 503, retryable.
    Unavailable,
}

/// Decides, after authentication and before any account is found or created, whether a
/// principal may sign in (spec D4): membership of an Entra group, an app role, an
/// allow-list in one's own store. It sees every verified claim.
#[async_trait]
pub trait Admission: Send + Sync + fmt::Debug {
    async fn admit(&self, principal: &Principal) -> AdmissionDecision;
}

/// A provider id: a lower-case letter, then up to 31 lower-case letters, digits or `-`.
pub fn is_provider_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some('a'..='z'))
        && id.len() <= 32
        && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-'))
}

/// A refused token, logged and answered (spec D9): `auth.entra.rejected` and
/// `entra_token_invalid` for Entra ID, as before; else `auth.external.rejected` with the
/// provider, and `token_invalid`.
pub(crate) fn rejected(provider: &str, reason: &'static str) -> AuthError {
    rejected_by(provider, reason, None)
}

/// As [`rejected`]; with the `request_id` an external token validator was (or would have
/// been) sent, the event also carries `validator = true` and that `request_id`, else
/// neither field at all.
pub(crate) fn rejected_by(
    provider: &str,
    reason: &'static str,
    request_id: Option<&str>,
) -> AuthError {
    let validator = request_id.is_some().then_some(true);
    if provider == ENTRA_PROVIDER {
        tracing::warn!(
            target: "security",
            event = "auth.entra.rejected",
            reason,
            validator,
            request_id,
            "an Entra ID access token was refused"
        );
        AuthError::EntraTokenInvalid
    } else {
        tracing::warn!(
            target: "security",
            event = "auth.external.rejected",
            provider,
            reason,
            validator,
            request_id,
            "an identity token was refused"
        );
        AuthError::TokenInvalid
    }
}

/// The authenticator cannot check tokens now: `entra_unavailable` for Entra ID, else
/// `identity_unavailable`. Its own text is not logged here: it is the authenticator's to
/// log (the built-in Entra ID check does).
pub(crate) fn unavailable(provider: &str) -> AuthError {
    tracing::warn!(
        provider,
        "a sign-in failed: the identity provider cannot check tokens now"
    );
    if provider == ENTRA_PROVIDER {
        AuthError::EntraUnavailable
    } else {
        AuthError::IdentityUnavailable
    }
}

/// The admission refused an authenticated user: `auth.external.not_permitted` with the
/// provider and the issuer, and `sign_in_not_permitted`.
pub(crate) fn not_permitted(principal: &Principal) -> AuthError {
    tracing::warn!(
        target: "security",
        event = "auth.external.not_permitted",
        provider = %principal.provider,
        issuer = %principal.issuer,
        "an authenticated user may not sign in here"
    );
    AuthError::SignInNotPermitted
}

/// The admission cannot decide now: `identity_unavailable`, whatever the provider.
pub(crate) fn admission_unavailable(provider: &str) -> AuthError {
    tracing::warn!(
        provider,
        "a sign-in failed: the admission cannot decide now"
    );
    AuthError::IdentityUnavailable
}

/// A claim kept for display only: trimmed, 1 to 254 characters, no control characters.
pub(crate) fn informational(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    let fits =
        !value.is_empty() && value.chars().count() <= 254 && !value.chars().any(char::is_control);
    fits.then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_key_route_is_named_after_its_provider() {
        assert_eq!(AGENT_KEY_ROUTE, format!("/v1/auth/{AGENT_KEY_PROVIDER}"));
    }

    #[test]
    fn provider_ids_are_short_lower_case_names() {
        let longest = "a".repeat(32);
        for id in ["entra", "acme-id", "a", "x9", longest.as_str()] {
            assert!(is_provider_id(id), "{id}");
        }
        let too_long = "a".repeat(33);
        for id in [
            "",
            "Acme",
            "9a",
            "-a",
            "a b",
            "a_b",
            "a:b",
            "é",
            too_long.as_str(),
        ] {
            assert!(!is_provider_id(id), "{id}");
        }
    }

    #[derive(Debug)]
    struct Refusing;

    #[async_trait]
    impl Authenticator for Refusing {
        fn provider(&self) -> &str {
            "acme"
        }

        fn max_session(&self) -> Duration {
            Duration::from_secs(60)
        }

        async fn authenticate(&self, token: &str) -> Result<Principal, AuthenticationError> {
            Err(AuthenticationError::Unavailable(format!(
                "{} bytes",
                token.len()
            )))
        }
    }

    #[tokio::test]
    async fn authenticating_with_request_metadata_defaults_to_authenticate() {
        let meta = RequestMeta {
            original_uri: Some("https://push.example/v1/auth/acme".to_owned()),
            method: Some("POST".to_owned()),
            client_ip: "198.51.100.7".parse().ok(),
            request_id: Some("r-1".to_owned()),
        };
        assert_eq!(
            Refusing.authenticate_with("abc", &meta).await,
            Err(AuthenticationError::Unavailable("3 bytes".to_owned()))
        );
    }
}
