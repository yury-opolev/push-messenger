//! Tray-owned OAuth; non-secret status discovery and a bounded stdio/IPC MCP adapter.
use serde::{Deserialize, Serialize};

pub const LINK_ENV: &str = "PUSH_TRAY_CONNECTIONS";
pub const MAX_CONTROL_BYTES: usize = 64 * 1024;
pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;

pub mod adapter;
#[cfg(feature = "runtime")]
pub mod protocol;
mod redirect;
pub use redirect::{LoopbackRedirect, Redirect, private_redirect, validate_configs};
#[cfg(feature = "runtime")]
pub mod runtime;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionConfig {
    pub name: String,
    pub url: String,
    pub client_id: String,
    pub scopes: Vec<String>,
    #[serde(default)]
    pub authority: Option<String>,
    #[serde(default)]
    pub redirect_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<Redirect>,
    #[serde(default, skip_serializing_if = "Resource::is_default")]
    pub resource: Resource,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum Resource {
    #[default]
    Default,
    Omit,
    Uri(String),
}

impl Resource {
    fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}

impl Serialize for Resource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Uri(value) => serializer.serialize_str(value),
            Self::Omit => serializer.serialize_bool(false),
            Self::Default => serializer.serialize_unit(),
        }
    }
}

impl<'de> Deserialize<'de> for Resource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::String(value) => Ok(Self::Uri(value)),
            serde_json::Value::Bool(false) | serde_json::Value::Null => Ok(Self::Omit),
            _ => Err(serde::de::Error::custom(
                "resource requires an absolute URI, false or null",
            )),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Selection {
    #[default]
    None,
    Names(Vec<String>),
}

impl Selection {
    pub fn contains(&self, name: &str) -> bool {
        matches!(self, Self::Names(names) if names.iter().any(|n| n == name))
    }
    pub fn enabled(&self) -> bool {
        matches!(self, Self::Names(names) if !names.is_empty())
    }
}

pub fn valid_name(name: &str) -> bool {
    (2..=31).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl ConnectionConfig {
    pub fn resource_indicator(&self) -> Option<&str> {
        match &self.resource {
            Resource::Default => Some(&self.url),
            Resource::Omit => None,
            Resource::Uri(value) => Some(value),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err("connection names require [a-z][a-z0-9-]{1,30}".into());
        }
        secure_url(&self.url)?;
        if let Some(authority) = &self.authority {
            secure_url(authority)?;
        }
        self.validate_redirect()?;
        if let Resource::Uri(value) = &self.resource {
            let uri = url::Url::parse(value).map_err(|_| "resource requires an absolute URI")?;
            if value.len() > 4096
                || value.chars().any(|c| c.is_control() || c.is_whitespace())
                || value.contains('\\')
                || !redirect::valid_percent_encoding(value)
                || uri.fragment().is_some()
                || !uri.username().is_empty()
                || uri.password().is_some()
            {
                return Err("resource requires an absolute URI of at most 4096 bytes, without credentials, whitespace or fragment".into());
            }
        }
        if self.client_id.is_empty()
            || self.client_id.len() > 4096
            || self.scopes.len() > 64
            || self.scopes.iter().any(|s| s.is_empty() || s.len() > 1024)
        {
            return Err("explicit public client_id and scopes are required".into());
        }
        Ok(())
    }
}

pub fn secure_url(value: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(value).map_err(|_| "invalid connection URL")?;
    let test_loopback = cfg!(test) && url.host_str() == Some("127.0.0.1") && url.scheme() == "http";
    if (url.scheme() != "https" && !test_loopback)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("connection URLs require HTTPS and no credentials or fragment".into());
    }
    Ok(url)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Starting,
    SigningIn,
    Ready,
    NeedsSignIn,
    SignedOut,
    Failing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub mode: String,
    pub resource: String,
    pub state: State,
    pub account: Option<String>,
    pub scopes: Vec<String>,
    pub expires_at: Option<u64>,
    pub last_use: Option<u64>,
    pub last_status: Option<u16>,
    pub error: Option<String>,
}

impl Status {
    pub fn needs_you(&self) -> bool {
        matches!(
            self.state,
            State::NeedsSignIn | State::SignedOut | State::Failing
        )
    }
}

/// Status only: discovery never contains codes, tokens or local bearer capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub connections: Vec<Status>,
}

impl Link {
    pub fn validate(&self) -> Result<(), String> {
        if self.connections.len() > 32 || self.connections.iter().any(|s| !valid_name(&s.name)) {
            return Err("invalid tray response".into());
        }
        Ok(())
    }
    pub fn servers(&self, selection: &Selection) -> serde_json::Map<String, serde_json::Value> {
        let exe = std::env::current_exe().unwrap_or_else(|_| "push-agent-bridge".into());
        let Selection::Names(names) = selection else {
            return Default::default();
        };
        names
            .iter()
            .filter(|n| valid_name(n))
            .map(|name| {
                (
                    name.clone(),
                    serde_json::json!({
                        "type":"stdio", "command":exe, "args":["connect",name]
                    }),
                )
            })
            .collect()
    }
    pub fn notices(&self, selection: &Selection) -> Vec<String> {
        let Selection::Names(names) = selection else {
            return vec![];
        };
        names
            .iter()
            .filter(|n| {
                !self
                    .connections
                    .iter()
                    .any(|s| &s.name == *n && s.state == State::Ready)
            })
            .map(|n| format!("{n} is not signed in on this machine; sign in from the tray"))
            .collect()
    }
}

pub fn discovery_endpoint() -> Option<push_bridge_control::Endpoint> {
    #[cfg(windows)]
    {
        use sha2::Digest;
        let sid = push_bridge_control::transport::current_user_sid().ok()?;
        Some(push_bridge_control::Endpoint::Pipe(format!(
            r"\\.\pipe\push-agent-tray-connections-{:x}",
            sha2::Sha256::digest(sid.as_bytes())
        )))
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            use std::os::unix::fs::DirBuilderExt;
            let runtime = std::path::PathBuf::from(std::env::var_os("HOME")?)
                .join("Library")
                .join("Application Support")
                .join("push-messenger");
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&runtime)
                .ok()?;
            // macOS sun_path is only 104 bytes. The generic bridge suffix alone
            // overflows it even for a normal /Users/runner home directory.
            return Some(push_bridge_control::Endpoint::Socket(
                runtime.join("ipc").join("c.sock"),
            ));
        }
        push_bridge_control::endpoint("tray-connections")
    }
}

pub async fn discover() -> Result<Link, String> {
    use tokio::io::AsyncWriteExt;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let endpoint = discovery_endpoint().ok_or("no user runtime directory")?;
        let mut stream = push_bridge_control::transport::connect_same_user(&endpoint)
            .await
            .map_err(|_| "tray unavailable")?;
        stream
            .write_all(b"{\"status\":true}\n")
            .await
            .map_err(|_| "tray unavailable")?;
        let value = adapter::read_message(&mut tokio::io::BufReader::new(stream), MAX_MESSAGE)
            .await
            .map_err(|_| "tray unavailable")?
            .ok_or("tray unavailable")?;
        let link: Link = serde_json::from_slice(&value).map_err(|_| "invalid tray response")?;
        link.validate()?;
        Ok(link)
    })
    .await
    .map_err(|_| "tray discovery timed out")?
}

/// One bounded message over the same authenticated transport as the adapters.
/// The relay never starts the tray or persists the callback.
pub async fn relay_callback(uri: &str) -> Result<(), String> {
    let endpoint =
        discovery_endpoint().ok_or("Tray is not running. Start it and sign in again.")?;
    relay_callback_to(&endpoint, uri).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackOutcome {
    Accepted,
    ProviderError,
    NoPending,
    Expired,
    StateMismatch,
    RedirectMismatch,
    InvalidParameters,
}

impl CallbackOutcome {
    fn accepted(self) -> bool {
        matches!(self, Self::Accepted | Self::ProviderError)
    }

    fn message(self) -> &'static str {
        match self {
            Self::Accepted => "OAuth callback accepted.",
            Self::ProviderError => "Sign-in failed. See Last error in the tray Connections tab.",
            Self::NoPending => "No pending sign-in. Start sign-in from the tray.",
            Self::Expired => "OAuth sign-in expired. Sign in again from the tray.",
            Self::StateMismatch => "OAuth callback state mismatch. Use the latest sign-in link.",
            Self::RedirectMismatch => {
                "OAuth callback redirect mismatch. Check the registered redirect."
            }
            Self::InvalidParameters => {
                "OAuth callback has invalid parameters. Sign in again from the tray."
            }
        }
    }
}

async fn relay_callback_to(
    endpoint: &push_bridge_control::Endpoint,
    uri: &str,
) -> Result<(), String> {
    if uri.len() > 16 * 1024 || uri.contains(['\0', '\r', '\n']) {
        return Err("Invalid OAuth callback.".into());
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let mut stream = push_bridge_control::transport::connect_same_user(endpoint)
            .await
            .map_err(|_| "Tray is not running. Start it and sign in again.")?;
        adapter::write_message(&mut stream, &serde_json::json!({"oauth_callback": uri}))
            .await
            .map_err(|_| "Cannot deliver OAuth callback.")?;
        let bytes = adapter::read_message(&mut tokio::io::BufReader::new(stream), 1024)
            .await
            .map_err(|_| "Cannot deliver OAuth callback.")?
            .ok_or("Tray did not acknowledge OAuth callback.")?;
        let reply: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid tray response.")?;
        if reply == serde_json::json!({"accepted":true}) {
            Ok(())
        } else {
            let outcome: CallbackOutcome = serde_json::from_value(reply["reason"].clone())
                .map_err(|_| "Invalid tray response.")?;
            if reply["accepted"].as_bool() != Some(outcome.accepted()) {
                return Err("Invalid tray response.".into());
            }
            if outcome == CallbackOutcome::Accepted {
                Ok(())
            } else {
                Err(outcome.message().into())
            }
        }
    })
    .await
    .map_err(|_| "OAuth callback delivery timed out.")?
}

#[cfg(all(test, feature = "runtime"))]
mod protocol_tests;
#[cfg(test)]
mod revised_tests;
