//! The SDK's client for one agent, and its first sign-in: with the owner's code or with
//! the key alone.

use std::path::Path;
use std::sync::Arc;

use push_sdk::{Account, AgentSigner, Client, Events, Platform, SdkError};

use crate::config::Config;
use crate::messenger::Reconnect;
use crate::signer::{KeyError, open_key};
use crate::state::{self, BridgeSecretStore, StateError, StateFile};

/// An agent that the server knows on this device.
pub struct SignedIn {
    pub account: Account,
    /// The thumbprint of the agent's key.
    pub thumbprint: String,
}

/// Why the first sign-in failed.
#[derive(Debug)]
pub enum SignInError {
    Key(KeyError),
    State(StateError),
    /// The client could not start; nothing was sent.
    Client(SdkError),
    /// The server refused, or there was no answer.
    Server(SdkError),
}

/// A client with the in-memory database and the bridge's secret store.
pub fn open_client(config: &Config, state: &Arc<StateFile>) -> Result<(Client, Events), SdkError> {
    let mut sdk = push_sdk::Config::new(&config.api_url, &config.socket_url(), ":memory:");
    sdk.host = config.host.clone();
    sdk.allow_insecure_transport = config.allow_insecure_transport;
    // The owner's images reach the backend (docs/agent-bridge.md, "Images").
    sdk.attachments = true;
    // Files go to the inbox and come back with send_file (docs/agent-bridge.md, "Files").
    sdk.files = true;
    // The bridge records the agent's turns and actions for the audit trail.
    sdk.agent_actions = true;
    // Calls are advertised later, while the voice adapter can listen; until then the
    // owner's app shows the agent as unreachable.
    sdk.calls = false;
    Client::open(sdk, Arc::new(BridgeSecretStore::new(Arc::clone(state))))
}

/// Signs the agent of `dir` in once. With `code`, the owner's one-time code, it opens the
/// key or makes it, and enrolls it. Without, the key must be there. The device is kept in
/// `state.json`; the agent's user id is the caller's to store.
pub async fn sign_in_once(
    config: &Config,
    dir: &Path,
    code: Option<&str>,
) -> Result<SignedIn, SignInError> {
    let key = open_key(&config.key, dir, code.is_some()).map_err(SignInError::Key)?;
    let state = StateFile::load(&dir.join(state::FILE_NAME))
        .map(Arc::new)
        .map_err(SignInError::State)?;
    let (client, _events) = open_client(config, &state).map_err(SignInError::Client)?;
    let signer = Arc::clone(&key.signer);
    let (audience, device_name) = (config.audience(), config.device_name());
    let account = match code {
        Some(code) => {
            client
                .enroll_with_agent_key(
                    signer,
                    Some(&audience),
                    code,
                    &device_name,
                    Platform::Desktop,
                )
                .await
        }
        None => {
            client
                .sign_in_with_agent_key(signer, Some(&audience), &device_name, Platform::Desktop)
                .await
        }
    };
    let _ = client.close().await;
    Ok(SignedIn {
        account: account.map_err(SignInError::Server)?,
        thumbprint: key.thumbprint(),
    })
}

/// Signs the client in again and connects it: the messenger's `reconnect`. A failed
/// sign-in connects anyway, so the old session keeps working when it still can.
pub fn reconnect(
    client: &Client,
    signer: &Arc<dyn AgentSigner>,
    audience: &str,
    device_name: &str,
) -> Reconnect {
    let (client, signer) = (client.clone(), Arc::clone(signer));
    let (audience, device_name) = (audience.to_owned(), device_name.to_owned());
    Arc::new(move || {
        let (client, signer) = (client.clone(), Arc::clone(&signer));
        let (audience, device_name) = (audience.clone(), device_name.clone());
        Box::pin(async move {
            let signed_in = client
                .sign_in_with_agent_key(signer, Some(&audience), &device_name, Platform::Desktop)
                .await;
            let connected = client.connect();
            signed_in.map(drop)?;
            connected
        })
    })
}
