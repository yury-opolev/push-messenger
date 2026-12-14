//! Tray-owned MCP authentication; the bridge uses only the non-secret configuration and
//! local links. Enable `runtime` only in the desktop supervisor.

use std::fmt;

use serde::{Deserialize, Serialize};

pub const LINK_ENV: &str = "PUSH_TRAY_CONNECTIONS";
pub const DISCOVERY_ID: &str = "tray-connections";
pub const MAX_CONTROL_BYTES: usize = 64 * 1024;

#[cfg(feature = "runtime")]
pub mod runtime;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub name: String,
    #[serde(flatten)]
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Mode {
    Oauth {
        url: String,
        #[serde(default)]
        client_id: Option<String>,
        #[serde(default)]
        scopes: Vec<String>,
        #[serde(default)]
        authority: Option<String>,
        #[serde(default)]
        broker: Broker,
    },
    Helper {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        ready: Ready,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Broker {
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    pub http_path: String,
    #[serde(default = "ready_timeout")]
    pub timeout_s: u64,
}

fn ready_timeout() -> u64 {
    120
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Selection {
    #[default]
    None,
    Names(Vec<String>),
    All(All),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum All {
    #[serde(rename = "all")]
    All,
}

impl Selection {
    pub fn contains(&self, name: &str) -> bool {
        match self {
            Self::None => false,
            Self::All(_) => true,
            Self::Names(names) => names.iter().any(|n| n == name),
        }
    }

    pub fn enabled(&self) -> bool {
        !matches!(self, Self::None) && !matches!(self, Self::Names(n) if n.is_empty())
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "push"
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl ConnectionConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(
                "connection names must be 1–64 ASCII letters, digits, '-' or '_' (not 'push')"
                    .into(),
            );
        }
        match &self.mode {
            Mode::Oauth {
                url,
                authority,
                client_id,
                scopes,
                ..
            } => {
                secure_url(url)?;
                if let Some(authority) = authority {
                    secure_url(authority)?;
                }
                if client_id
                    .as_ref()
                    .is_some_and(|s| s.is_empty() || s.len() > 4096)
                    || scopes.len() > 64
                    || scopes.iter().any(|s| s.len() > 1024)
                {
                    return Err("invalid OAuth client or scopes".into());
                }
            }
            Mode::Helper {
                command,
                args,
                ready,
            } => {
                if command.is_empty()
                    || !args.iter().any(|a| a.contains("{port}"))
                    || !ready.http_path.starts_with('/')
                    || ready.http_path.starts_with("//")
                    || ready.http_path.contains(['\r', '\n', '#', '?'])
                    || !(1..=300).contains(&ready.timeout_s)
                {
                    return Err("helper requires a command, {port}, a local readiness path and timeout 1–300 s".into());
                }
            }
        }
        Ok(())
    }
}

/// HTTPS only, except literal loopback HTTP for local test/development servers.
pub fn secure_url(value: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(value).map_err(|_| "invalid connection URL")?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if (url.scheme() != "https" && !(local && url.scheme() == "http"))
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
    pub output: Vec<String>,
}

impl Status {
    pub fn needs_you(&self) -> bool {
        matches!(
            self.state,
            State::NeedsSignIn | State::SignedOut | State::Failing
        )
    }
}

/// Contains only the per-launch LOCAL capability, never an upstream OAuth token.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub base_url: String,
    pub secret: String,
    pub connections: Vec<Status>,
}

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Link")
            .field("base_url", &self.base_url)
            .field("connections", &self.connections)
            .finish_non_exhaustive()
    }
}

impl Link {
    pub fn validate(&self) -> Result<(), String> {
        let u = secure_url(&self.base_url)?;
        if u.scheme() != "http"
            || u.host_str() != Some("127.0.0.1")
            || u.port().is_none()
            || u.path() != "/"
            || u.query().is_some()
            || self.secret.len() != 64
            || !self.secret.bytes().all(|b| b.is_ascii_hexdigit())
            || self.connections.iter().any(|s| !valid_name(&s.name))
        {
            return Err("invalid tray connection link".into());
        }
        Ok(())
    }

    pub fn servers(&self, selection: &Selection) -> serde_json::Map<String, serde_json::Value> {
        let mut names: std::collections::BTreeSet<_> = self
            .connections
            .iter()
            .filter(|s| selection.contains(&s.name))
            .map(|s| s.name.clone())
            .collect();
        if let Selection::Names(selected) = selection {
            names.extend(selected.iter().filter(|n| valid_name(n)).cloned());
        }
        names
            .into_iter()
            .map(|name| {
                (
                    name.clone(),
                    serde_json::json!({
                        "type": "http", "url": format!("{}mcp/{}", self.base_url, name),
                        "headers": {"Authorization": format!("Bearer {}", self.secret)}
                    }),
                )
            })
            .collect()
    }

    pub fn notices(&self, selection: &Selection) -> Vec<String> {
        let mut names: Vec<_> = self
            .connections
            .iter()
            .filter(|s| selection.contains(&s.name) && s.state != State::Ready)
            .map(|s| s.name.clone())
            .collect();
        if let Selection::Names(selected) = selection {
            names.extend(
                selected
                    .iter()
                    .filter(|n| !self.connections.iter().any(|s| &s.name == *n))
                    .cloned(),
            );
        }
        names.sort();
        names.dedup();
        names
            .into_iter()
            .map(|n| format!("{n} is not signed in on this machine; sign in from the tray"))
            .collect()
    }
}

pub fn discovery_endpoint() -> Option<push_bridge_control::Endpoint> {
    #[cfg(windows)]
    let id = format!(
        "{DISCOVERY_ID}-{}",
        push_bridge_control::transport::current_user_sid().ok()?
    );
    #[cfg(not(windows))]
    let id = DISCOVERY_ID.to_owned();
    push_bridge_control::endpoint(&id)
}

/// A bounded, same-user-only capability exchange. No secret is stored on disk.
pub async fn discover() -> Result<Link, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let endpoint = discovery_endpoint().ok_or("no user runtime directory")?;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut stream = push_bridge_control::transport::connect_same_user(&endpoint)
            .await
            .map_err(|_| "tray unavailable")?;
        stream
            .write_all(b"connections\n")
            .await
            .map_err(|_| "tray unavailable")?;
        let mut bytes = Vec::new();
        stream
            .take((MAX_CONTROL_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "tray unavailable")?;
        if bytes.len() > MAX_CONTROL_BYTES {
            return Err("tray response too large".into());
        }

        let link: Link = serde_json::from_slice(&bytes).map_err(|_| "invalid tray response")?;
        link.validate()?;
        Ok(link)
    })
    .await
    .map_err(|_| "tray discovery timed out")?
}

#[cfg(test)]
mod tests;
