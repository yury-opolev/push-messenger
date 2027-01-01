//! Computers that a person connected once (docs/computers.md). A computer proves its key with a
//! single-use assertion. Only the key's thumbprint is stored.

use std::time::Duration;

use crate::Auth;
use crate::agent_key::computer::{self, ComputerAssertion, Purpose};
use crate::error::AuthError;
use crate::service::unix_now;

pub(crate) mod approval;
mod changes;
mod connect;
mod counted;
mod grants;
pub(crate) mod life;
pub(crate) mod names;
pub(crate) mod places;
mod room;
mod routes;
pub(crate) mod sessions;
pub(crate) mod sweep;
mod wake;

pub(crate) use connect::ConnectProof;
pub(crate) use grants::GrantRequest;
pub(crate) use routes::computer_routes;
pub(crate) use sweep::start_sweep;

/// The rules for computers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerSettings {
    /// The `aud` of every assertion.
    pub audience: String,
    /// The web app whose page `/connect` connects a computer.
    pub web_url: Option<String>,
    /// Whether a code that a person types connects a computer.
    pub typed_codes: bool,
    /// The most connected computers of one person.
    pub per_person: u16,
    /// A computer ends after this many days without use.
    pub unused_days: u16,
    /// A computer is refused after this many days without a sign-in of its owner; 0 is off.
    pub owner_sign_in_days: u16,
    /// The most session agents of one person that are not archived.
    pub open_sessions: u16,
    /// The most new session agents of one person in an hour.
    pub new_sessions_per_hour: u16,
    /// A session agent is archived after this many days offline.
    pub archive_days: u16,
    /// How long a session agent stays signed in before the computer signs it in again.
    pub max_session: Duration,
}

impl ComputerSettings {
    /// The default rules, for assertions to `audience`.
    pub fn for_audience(audience: &str) -> Self {
        Self {
            audience: audience.to_owned(),
            web_url: None,
            typed_codes: true,
            per_person: 10,
            unused_days: 90,
            owner_sign_in_days: 30,
            open_sessions: 50,
            new_sessions_per_hour: 30,
            archive_days: 7,
            max_session: Duration::from_secs(24 * 3600),
        }
    }
}

impl Auth {
    /// The service with computers, or without them.
    pub fn with_computers(mut self, settings: Option<ComputerSettings>) -> Self {
        self.computers = settings;
        self
    }

    /// The rules for computers; not found when there are none here.
    fn computer_settings(&self) -> Result<&ComputerSettings, AuthError> {
        self.computers.as_ref().ok_or(AuthError::NotFound)
    }

    /// Checks an assertion for `purpose` and uses it up.
    async fn use_computer_assertion(
        &self,
        token: &str,
        purpose: &Purpose,
    ) -> Result<ComputerAssertion, AuthError> {
        self.use_assertion_for(token, |found| found == purpose)
            .await
    }

    /// Checks an assertion whose purpose `is_wanted`, and uses it up.
    async fn use_assertion_for(
        &self,
        token: &str,
        is_wanted: impl Fn(&Purpose) -> bool,
    ) -> Result<ComputerAssertion, AuthError> {
        let audience = &self.computer_settings()?.audience;
        let assertion = computer::verify(token, audience, unix_now()).map_err(refused)?;
        if !is_wanted(&assertion.purpose) {
            return Err(refused("purpose"));
        }
        let use_of = (assertion.thumbprint.as_str(), assertion.jti.as_str());
        if crate::agent_key::first_use(&self.pool, use_of, assertion.exp).await? {
            Ok(assertion)
        } else {
            Err(refused("replay"))
        }
    }
}

/// The answer to an assertion that is not accepted. Only the log says why.
fn refused(reason: &'static str) -> AuthError {
    tracing::warn!(target: "security", event = "auth.computer.refused", reason, "refused");
    AuthError::TokenInvalid
}
