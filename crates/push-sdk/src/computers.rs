//! Computers and the agents of their sessions (docs/computers.md): connecting a computer with its
//! key, and what the agent of a session asks.

use std::sync::Arc;

use push_domain::UserId;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::SdkError;
use crate::agent_key::{AgentClaims, AgentSigner, ComputerPurpose, signed};
use crate::auth::{AuthApi, once, unreadable};
use crate::credentials::unix_now;

/// What the server says to a program that wants to connect its computer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ComputersConfig {
    /// The audience of every assertion.
    pub audience: String,
    /// The web app with the page `/connect`; `None`: only a typed code connects.
    pub web_url: Option<String>,
    /// Whether a typed code connects. A server that does not say so takes one.
    #[serde(default = "is_taken")]
    pub typed_codes: bool,
}

fn is_taken() -> bool {
    true
}

/// What connects a computer besides its key. No Debug: it holds the code.
pub enum ConnectCode<'a> {
    /// The code that the browser brought, and the secret behind its challenge.
    Granted { code: &'a str, verifier: &'a str },
    /// A code that the person typed, and the name for the computer.
    Typed { code: &'a str, name: &'a str },
}

/// Another session of the same owner, as the agent of a session sees it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OtherSession {
    pub user_id: UserId,
    pub display_name: String,
    pub computer_id: Uuid,
    pub computer_name: String,
    /// `None`: the server cannot tell now.
    pub online: Option<bool>,
}

/// The sign-in of the agent of one session, with the key of its computer.
#[derive(Clone)]
pub struct SessionSignIn {
    /// The computer's key.
    pub signer: Arc<dyn AgentSigner>,
    /// From [`ComputersConfig::audience`].
    pub audience: String,
    /// The reference of the session: 16 to 128 characters of `A-Z a-z 0-9 - _`. Use a hash.
    pub reference: String,
    /// The name of a new agent.
    pub display_name: String,
}

impl SessionSignIn {
    /// A registration token for a new device of the session's agent.
    pub(crate) async fn registration(&self, auth: &AuthApi) -> Result<String, SdkError> {
        let purpose = ComputerPurpose::Session(self.reference.clone());
        let token = assertion(&self.signer, &self.audience, purpose).await?;
        let body = json!({ "token": token, "display_name": self.display_name });
        let request = auth.request(Method::POST, "/v1/computers/sessions");
        let answer = once(request.json(&body)).await?;
        text(&answer, "registration_token")
    }
}

/// The routes that a computer calls with its key.
pub struct ComputerApi {
    auth: AuthApi,
}

impl ComputerApi {
    /// For auth-svc at `auth_url`; `host` and `allow_insecure` as in [`crate::Config`].
    pub fn new(auth_url: &str, host: Option<&str>, allow_insecure: bool) -> Result<Self, SdkError> {
        crate::client::check_auth_url(auth_url, allow_insecure)?;
        Ok(Self {
            auth: AuthApi::new(auth_url, host)?,
        })
    }

    /// The server's settings; `not_found` when it has no computers.
    pub async fn config(&self) -> Result<ComputersConfig, SdkError> {
        let answer = once(self.auth.request(Method::GET, "/v1/computers/config")).await?;
        serde_json::from_value(answer).map_err(|_| unreadable("the settings of computers"))
    }

    /// Connects the computer that has this key to the person who made the code. Returns the
    /// computer's id.
    pub async fn connect(
        &self,
        signer: &Arc<dyn AgentSigner>,
        audience: &str,
        code: &ConnectCode<'_>,
    ) -> Result<Uuid, SdkError> {
        let token = assertion(signer, audience, ComputerPurpose::Connect).await?;
        let body = match code {
            ConnectCode::Granted { code, verifier } => {
                json!({ "token": token, "code": code, "verifier": verifier })
            }
            ConnectCode::Typed { code, name } => {
                json!({ "token": token, "enrollment_code": code, "name": name })
            }
        };
        let request = self.auth.request(Method::POST, "/v1/computers");
        let answer = once(request.json(&body)).await?;
        let id = text(&answer, "computer_id")?;
        id.parse().map_err(|_| unreadable("the computer's id"))
    }

    /// Disconnects the computer that has this key.
    pub async fn disconnect(
        &self,
        signer: &Arc<dyn AgentSigner>,
        audience: &str,
    ) -> Result<(), SdkError> {
        let token = assertion(signer, audience, ComputerPurpose::Disconnect).await?;
        let request = self.auth.request(Method::POST, "/v1/computers/disconnect");
        once(request.json(&json!({ "token": token }))).await?;
        Ok(())
    }
}

impl AuthApi {
    /// `GET /v1/computers/sessions`, for the agent of a session.
    pub(crate) async fn other_sessions(
        &self,
        access_token: &str,
    ) -> Result<Vec<OtherSession>, SdkError> {
        let request = self.request(Method::GET, "/v1/computers/sessions");
        let mut answer = once(request.bearer_auth(access_token)).await?;
        serde_json::from_value(answer["sessions"].take())
            .map_err(|_| unreadable("the list of sessions"))
    }
}

async fn assertion(
    signer: &Arc<dyn AgentSigner>,
    audience: &str,
    purpose: ComputerPurpose,
) -> Result<String, SdkError> {
    let claims = AgentClaims::of_computer(audience, unix_now(), purpose);
    signed(signer, claims).await
}

fn text(answer: &Value, field: &str) -> Result<String, SdkError> {
    let found = answer[field].as_str().map(str::to_owned);
    found.ok_or_else(|| unreadable("the answer about a computer"))
}

#[cfg(test)]
mod tests;
