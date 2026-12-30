//! How a sign-in proves who the user is.

use std::sync::Arc;

use push_domain::DeviceId;

use crate::SdkError;
use crate::agent_key::{AgentClaims, AgentSigner, signed};
use crate::auth::{AuthApi, Tokens};
use crate::computers::SessionSignIn;
use crate::credentials::unix_now;

/// How a sign-in proves who the user is.
pub(super) enum Proof {
    Password {
        email: String,
        password: String,
    },
    /// An Entra ID access token the app obtained (MSAL); `handle` names a new account.
    Entra {
        access_token: String,
        handle: Option<String>,
    },
    /// An agent's key, through the app's signer: a new assertion for every request.
    /// `enrollment_code` enrolls the agent (a new account) instead of signing it in.
    AgentKey {
        signer: Arc<dyn AgentSigner>,
        audience: String,
        enrollment_code: Option<String>,
    },
    /// A computer's key, for the agent of one of its sessions.
    Session(SessionSignIn),
}

impl Proof {
    /// Whether this sign-in takes a new device: it creates the account, so no earlier device can
    /// be its own, or it is for a session, whose devices live as long as its program.
    pub(super) fn enrolls(&self) -> bool {
        matches!(
            self,
            Self::AgentKey {
                enrollment_code: Some(_),
                ..
            } | Self::Session(_)
        )
    }

    /// New tokens for `device`, a device this client registered before.
    pub(super) async fn device(
        &self,
        auth: &AuthApi,
        device: DeviceId,
    ) -> Result<Tokens, SdkError> {
        match self {
            Self::Password { email, password } => auth.login_device(email, password, device).await,
            Self::Entra {
                access_token,
                handle,
            } => {
                auth.entra_device(access_token, handle.as_deref(), device)
                    .await
            }
            Self::AgentKey {
                signer, audience, ..
            } => {
                let assertion = agent_assertion(signer, audience).await?;
                auth.agent_key_device(&assertion, device).await
            }
            // It never has an earlier device.
            Self::Session(_) => Err(SdkError::NotSignedIn),
        }
    }

    /// A registration token for a new device.
    pub(super) async fn registration(&self, auth: &AuthApi) -> Result<String, SdkError> {
        match self {
            Self::Password { email, password } => auth.login(email, password).await,
            Self::Entra {
                access_token,
                handle,
            } => auth.entra(access_token, handle.as_deref()).await,
            Self::AgentKey {
                signer,
                audience,
                enrollment_code,
            } => {
                let assertion = agent_assertion(signer, audience).await?;
                auth.agent_key(&assertion, enrollment_code.as_deref()).await
            }
            Self::Session(session) => session.registration(auth).await,
        }
    }
}

/// A new assertion for `audience`, signed by the app's signer.
async fn agent_assertion(
    signer: &Arc<dyn AgentSigner>,
    audience: &str,
) -> Result<String, SdkError> {
    signed(signer, AgentClaims::new(audience, unix_now())).await
}
