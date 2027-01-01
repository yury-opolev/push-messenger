//! Configuration from environment variables.
//!
//! `PUSH_MESSAGING_TOKEN_FILE` supplies the token from a file read at startup and, with
//! `PUSH_SECRET_RELOAD=true`, again while the gateway runs.

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::HeaderName;
use push_credentials::{AzureConfig, ConfigProblem, RedisTarget, azure_for};
use push_proto::{DOWNLOAD_METHODS_VARIABLE, DownloadMethods};

use crate::limits_config::LimitsConfig;

/// How the gateway runs. Read from the environment by [`Config::from_env`]:
///
/// | Variable | Meaning | Default |
/// |---|---|---|
/// | `PUSH_MESSAGE_SVC_URL` | gRPC URL of message-svc | required |
/// | `PUSH_MESSAGING_TOKEN` | message-svc's token for its `Messaging` API, the same value as message-svc's: 32 to 256 visible ASCII characters | required |
/// | `PUSH_REDIS_AUTH` | `password` (the URL's password) or `azure-entra` (Entra ID tokens) | `password` |
/// | `PUSH_REDIS_URL` | Redis URL: `redis://:password@host:6379`; for `azure-entra` `rediss://host:10000` without credentials | required |
/// | `PUSH_REDIS_USER` | Entra mode: the Redis user, when it is not the token's object id | the token's `oid` |
/// | `PUSH_REDIS_CA_FILE` | Entra mode: a PEM bundle trusted instead of the system's roots | system roots |
/// | `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_FEDERATED_TOKEN_FILE`, `AZURE_AUTHORITY_HOST` | Entra mode: the identity (workload identity with the token file, else managed identity) | set by the AKS webhook |
/// | `PUSH_AUTH_URL` | base URL of auth-svc, whose `/v1/auth/jwks` holds the token keys | required |
/// | `PUSH_TOKEN_AUDIENCE` | the gateway's public URL (`wss://…/v1/socket`): the `aud` of the access tokens it accepts | required |
/// | `PUSH_LISTEN_ADDR` | address of the WebSocket endpoint `/v1/socket` | `0.0.0.0:8080` |
/// | `PUSH_HEALTH_ADDR` | address of `/healthz` and `/readyz` | `0.0.0.0:8081` |
/// | `PUSH_HEARTBEAT_MS` | client ping interval announced in `Ready` | `30000` |
/// | `PUSH_GROUPS` | `1` serves group requests; `0` refuses only the six group-management requests (create, add and remove members, leave, rename, set role) with `NOT_AVAILABLE`; groups that already exist still reach clients | `0` |
/// | `PUSH_CLIENT_IP_HEADER` | header with the client's IP, set by the ingress (`x-real-ip`); its last line, then last entry is used | the peer address |
/// | `PUSH_PRESENCE_GRACE_MS` | how long a closed connection still counts as online, so a reconnect within it is never shown offline; 0 to 120000 | `10000` |
/// | `PUSH_CALLS_ENABLED` | `1` offers 1:1 audio calls (docs/calls.md) to clients that advertise them, when message-svc offers them too; `0` answers call frames `NOT_AVAILABLE` | `0` |
/// | `PUSH_CALLS_ATTEMPTS_PER_HOUR` | `CallInvite` frames a user may send per hour, refused or not; 1 to 1000 | `30` |
/// | `PUSH_ATTACHMENTS_ENABLED` | `true` or `false`: serve image attachments (docs/attachments.md): mount `POST /v1/attachments` and `GET /v1/attachments/{id}` beside `/v1/socket` and offer them in `Ready` when message-svc serves them too; off, clients without them see `[image]` text instead | `false` |
/// | `PUSH_ATTACHMENT_MAX_BYTES` | the largest upload body in bytes, refused with 413 before message-svc sees more; 1 to 104857600 | `10485760` |
/// | `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` | attachment requests (uploads and downloads together) served at once, each until its response body is sent; one more is answered 503 with `Retry-After: 1`; 1 to 4096 | `64` |
/// | `PUSH_ATTACHMENT_DOWNLOAD_METHODS` | the forms of download that are taken, one or more of `token` (`Authorization: Bearer`), `header` (a link with its signature in `X-Attachment-Signature`) and `query` (a link with its signature in the URL); another form is refused with 403. message-svc needs the same value | `token,header,query` |
/// | `PUSH_SECRET_RELOAD` | `true` or `false`: read `PUSH_MESSAGING_TOKEN_FILE` again while running, so a rotation needs no restart (a mounted Secret's atomic update); the token must then come from its `_FILE`, and the health listener serves `/metrics` | `false` |
/// | `PUSH_SECRET_RELOAD_INTERVAL_SECONDS` | reload only: how often the file is read, 1 to 3600 | `30` |
///
/// The other limits are in [`LimitsConfig`].
///
/// `PUSH_DEV_AUTH=1` (the DEV ONLY identities without a token, removed in Plan 8) is
/// refused, so a deployment that still expects it fails at start-up.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub message_svc_url: String,
    /// The gateway's token for message-svc's `Messaging` API. Never shown.
    pub messaging_token: String,
    pub redis: RedisTarget,
    pub azure: Option<AzureConfig>,
    pub auth_url: String,
    pub token_audience: String,
    pub listen_addr: SocketAddr,
    pub health_addr: SocketAddr,
    pub heartbeat: Duration,
    /// Whether group requests are served.
    pub groups: bool,
    /// Where the ingress puts the client's IP, for the per-IP rate limits; without it the
    /// peer address counts. Only trust a header the proxy in front overwrites.
    pub client_ip_header: Option<HeaderName>,
    /// How long a closed connection keeps its presence lease.
    pub presence_grace: Duration,
    /// Whether calls are offered (when message-svc offers them too).
    pub calls: bool,
    /// `CallInvite` frames a user may send per hour.
    pub call_attempts_per_hour: u32,
    /// Whether the attachment routes are mounted and attachments offered (when message-svc
    /// offers them too).
    pub attachments: bool,
    /// The largest upload body, in bytes.
    pub attachment_max_bytes: u64,
    /// Attachment requests served at once.
    pub attachment_max_concurrent_requests: usize,
    /// The forms of download that are taken.
    pub attachment_download_methods: DownloadMethods,
    /// The limits of [`LimitsConfig`].
    pub limits: LimitsConfig,
    /// Runtime reload of the token file (`PUSH_SECRET_RELOAD`); none: read once.
    pub reload: Option<push_credentials::ReloadSettings>,
}

// The Redis URL carries a password and the token is a secret, so neither appears in debug
// output.
impl std::fmt::Debug for Config {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Config")
            .field("message_svc_url", &self.message_svc_url)
            .field("messaging_token", &"<redacted>")
            .field("redis", &self.redis)
            .field("azure", &self.azure)
            .field("auth_url", &self.auth_url)
            .field("token_audience", &self.token_audience)
            .field("listen_addr", &self.listen_addr)
            .field("health_addr", &self.health_addr)
            .field("heartbeat", &self.heartbeat)
            .field("groups", &self.groups)
            .field("client_ip_header", &self.client_ip_header)
            .field("presence_grace", &self.presence_grace)
            .field("calls", &self.calls)
            .field("call_attempts_per_hour", &self.call_attempts_per_hour)
            .field("attachments", &self.attachments)
            .field("attachment_max_bytes", &self.attachment_max_bytes)
            .field(
                "attachment_max_concurrent_requests",
                &self.attachment_max_concurrent_requests,
            )
            .field(
                "attachment_download_methods",
                &self.attachment_download_methods,
            )
            .field("limits", &self.limits)
            .field("reload", &self.reload)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("{0} must be set")]
    Missing(&'static str),
    #[error("{name}={value:?} is not valid: {reason}")]
    Invalid {
        name: &'static str,
        value: String,
        reason: String,
    },
}

fn max_concurrent_requests(lookup: &impl Fn(&str) -> Option<String>) -> Result<usize, ConfigError> {
    const NAME: &str = "PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS";
    let requests: usize = parsed(lookup, NAME, 64)?;
    if (1..=4096).contains(&requests) {
        return Ok(requests);
    }
    Err(ConfigError::Invalid {
        name: NAME,
        value: requests.to_string(),
        reason: "use 1 to 4096 requests".to_owned(),
    })
}

/// `PUSH_CALLS_ATTEMPTS_PER_HOUR`.
fn call_attempts(lookup: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    const NAME: &str = "PUSH_CALLS_ATTEMPTS_PER_HOUR";
    let attempts: u32 = parsed(lookup, NAME, 30)?;
    if (1..=1_000).contains(&attempts) {
        return Ok(attempts);
    }
    Err(ConfigError::Invalid {
        name: NAME,
        value: attempts.to_string(),
        reason: "use 1 to 1000 attempts".to_owned(),
    })
}

fn download_methods(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<DownloadMethods, ConfigError> {
    let value = lookup(DOWNLOAD_METHODS_VARIABLE);
    DownloadMethods::from_setting(value.as_deref()).map_err(|error| ConfigError::Invalid {
        name: DOWNLOAD_METHODS_VARIABLE,
        value: value.unwrap_or_default(),
        reason: error.to_string(),
    })
}

impl Config {
    /// Reads the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads variables through `lookup`, which returns a variable's value if it is set.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let required = |name: &'static str| {
            lookup(name)
                .filter(|value| !value.is_empty())
                .ok_or(ConfigError::Missing(name))
        };
        let heartbeat_ms: u64 = parsed(&lookup, "PUSH_HEARTBEAT_MS", 30_000)?;
        if !(1_000..=600_000).contains(&heartbeat_ms) {
            return Err(ConfigError::Invalid {
                name: "PUSH_HEARTBEAT_MS",
                value: heartbeat_ms.to_string(),
                reason: "use 1000 to 600000 milliseconds".to_owned(),
            });
        }
        let presence_grace_ms: u64 = parsed(&lookup, "PUSH_PRESENCE_GRACE_MS", 10_000)?;
        if presence_grace_ms > 120_000 {
            return Err(ConfigError::Invalid {
                name: "PUSH_PRESENCE_GRACE_MS",
                value: presence_grace_ms.to_string(),
                reason: "use 0 to 120000 milliseconds".to_owned(),
            });
        }
        let attachment_max_bytes: u64 =
            parsed(&lookup, "PUSH_ATTACHMENT_MAX_BYTES", 10 * 1024 * 1024)?;
        if !(1..=100 * 1024 * 1024).contains(&attachment_max_bytes) {
            return Err(ConfigError::Invalid {
                name: "PUSH_ATTACHMENT_MAX_BYTES",
                value: attachment_max_bytes.to_string(),
                reason: "use 1 to 104857600 bytes".to_owned(),
            });
        }
        match lookup("PUSH_DEV_AUTH").as_deref() {
            None | Some("") | Some("0") => {}
            Some(other) => {
                return Err(ConfigError::Invalid {
                    name: "PUSH_DEV_AUTH",
                    value: other.to_owned(),
                    reason: "DEV ONLY identities were removed: clients identify with access \
                             tokens"
                        .to_owned(),
                });
            }
        }
        let client_ip_header =
            match lookup("PUSH_CLIENT_IP_HEADER").filter(|v| !v.is_empty()) {
                None => None,
                Some(value) => Some(HeaderName::try_from(value.as_str()).map_err(|_| {
                    ConfigError::Invalid {
                        name: "PUSH_CLIENT_IP_HEADER",
                        value: value.clone(),
                        reason: "not a header name".to_owned(),
                    }
                })?),
            };
        let auth_url = required("PUSH_AUTH_URL")?;
        if !(auth_url.starts_with("http://") || auth_url.starts_with("https://")) {
            return Err(ConfigError::Invalid {
                name: "PUSH_AUTH_URL",
                value: auth_url,
                reason: "use an http:// or https:// URL".to_owned(),
            });
        }
        let lookup_dyn: &dyn Fn(&str) -> Option<String> = &lookup;
        let redis = RedisTarget::from_lookup(lookup_dyn).map_err(problem)?;
        let azure = azure_for(lookup_dyn, &[redis.mode()]).map_err(problem)?;
        let token = push_credentials::required_application_secret(&lookup, "PUSH_MESSAGING_TOKEN")
            .map_err(problem)?;
        messaging_token(&token).map_err(|reason| ConfigError::Invalid {
            name: "PUSH_MESSAGING_TOKEN",
            value: "<redacted>".to_owned(),
            reason,
        })?;
        let reload = push_credentials::secret_reload(lookup_dyn, &["PUSH_MESSAGING_TOKEN"])
            .map_err(problem)?;
        Ok(Self {
            message_svc_url: required("PUSH_MESSAGE_SVC_URL")?,
            messaging_token: token,
            redis,
            azure,
            auth_url,
            token_audience: required("PUSH_TOKEN_AUDIENCE")?,
            listen_addr: parsed(&lookup, "PUSH_LISTEN_ADDR", ([0, 0, 0, 0], 8080).into())?,
            health_addr: parsed(&lookup, "PUSH_HEALTH_ADDR", ([0, 0, 0, 0], 8081).into())?,
            heartbeat: Duration::from_millis(heartbeat_ms),
            groups: flag(&lookup, "PUSH_GROUPS")?,
            client_ip_header,
            presence_grace: Duration::from_millis(presence_grace_ms),
            calls: flag(&lookup, "PUSH_CALLS_ENABLED")?,
            call_attempts_per_hour: call_attempts(&lookup)?,
            attachments: true_or_false(&lookup, "PUSH_ATTACHMENTS_ENABLED")?,
            attachment_max_bytes,
            attachment_max_concurrent_requests: max_concurrent_requests(&lookup)?,
            attachment_download_methods: download_methods(&lookup)?,
            limits: LimitsConfig::from_lookup(&lookup)?,
            reload,
        })
    }

    /// auth-svc's JSON Web Key Set: the keys that sign access tokens.
    pub fn jwks_url(&self) -> String {
        format!("{}/v1/auth/jwks", self.auth_url.trim_end_matches('/'))
    }
}

/// `PUSH_MESSAGING_TOKEN`, at start-up and when reloaded: 32 to 256 visible ASCII
/// characters. The reason never shows the value.
pub(crate) fn messaging_token(value: &str) -> Result<(), String> {
    if (32..=256).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic()) {
        Ok(())
    } else {
        Err("use 32 to 256 visible ASCII characters".to_owned())
    }
}

/// A datastore or identity variable that is missing or invalid; values are never shown.
pub(crate) fn problem(problem: ConfigProblem) -> ConfigError {
    match problem {
        ConfigProblem::Missing(name) => ConfigError::Missing(name),
        ConfigProblem::Invalid { name, reason } => ConfigError::Invalid {
            name,
            value: "<redacted>".to_owned(),
            reason,
        },
    }
}

/// A variable parsed as `T`, or `default` when it is unset or empty.
pub(crate) fn parsed<T>(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: T,
) -> Result<T, ConfigError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match lookup(name).filter(|value| !value.is_empty()) {
        None => Ok(default),
        Some(value) => value.parse().map_err(|error: T::Err| ConfigError::Invalid {
            name,
            reason: error.to_string(),
            value,
        }),
    }
}

/// A switch: on only for exactly `1`; off when unset, empty or `0`. Anything else
/// (`true`, `yes`) is refused, so a typo can never leave it in doubt.
fn flag(lookup: &impl Fn(&str) -> Option<String>, name: &'static str) -> Result<bool, ConfigError> {
    match lookup(name).as_deref() {
        None | Some("") | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(ConfigError::Invalid {
            name,
            value: other.to_owned(),
            reason: "use 1 to enable or 0 to disable".to_owned(),
        }),
    }
}

/// `true` or `false` (as message-svc reads the same variable); off when unset or empty.
fn true_or_false(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<bool, ConfigError> {
    match lookup(name).as_deref() {
        None | Some("") | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(other) => Err(ConfigError::Invalid {
            name,
            value: other.to_owned(),
            reason: "use true or false".to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn mounted_messaging_token_matches_direct_configuration() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("gateway-mounted-keys-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("token");
        let expected = config(&REQUIRED).unwrap();
        std::fs::write(&path, format!("{}\n", expected.messaging_token)).unwrap();
        let mut variables = REQUIRED.to_vec();
        variables.retain(|(name, _)| *name != "PUSH_MESSAGING_TOKEN");
        variables.push(("PUSH_MESSAGING_TOKEN_FILE", path.to_str().unwrap()));
        assert_eq!(config(&variables).unwrap(), expected);
        variables.push(("PUSH_MESSAGING_TOKEN", &expected.messaging_token));
        let error = config(&variables).unwrap_err();
        assert!(!format!("{error:?} {error}").contains(&expected.messaging_token));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn secret_reload_is_off_by_default() {
        assert_eq!(config(&REQUIRED).unwrap().reload, None);
    }

    #[test]
    fn secret_reload_refuses_a_direct_messaging_token() {
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_SECRET_RELOAD", "true"));
        let error = config(&variables).unwrap_err();
        let shown = format!("{error:?} {error}");
        assert!(shown.contains("PUSH_MESSAGING_TOKEN"), "{shown}");
        assert!(shown.contains("_FILE"), "{shown}");
        assert!(!shown.contains(REQUIRED[1].1), "{shown}");
    }

    #[test]
    fn secret_reload_collects_the_token_file() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("gateway-reload-files-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("token");
        std::fs::write(&path, format!("{}\n", REQUIRED[1].1)).unwrap();
        let mut variables = REQUIRED.to_vec();
        variables.retain(|(name, _)| *name != "PUSH_MESSAGING_TOKEN");
        variables.extend([
            ("PUSH_MESSAGING_TOKEN_FILE", path.to_str().unwrap()),
            ("PUSH_SECRET_RELOAD", "true"),
            ("PUSH_SECRET_RELOAD_INTERVAL_SECONDS", "9"),
        ]);
        let configured = config(&variables);
        std::fs::remove_dir_all(&directory).unwrap();
        let configured = configured.unwrap();
        assert_eq!(configured.messaging_token, REQUIRED[1].1);
        assert_eq!(
            configured.reload,
            Some(push_credentials::ReloadSettings {
                interval: Duration::from_secs(9),
                files: [("PUSH_MESSAGING_TOKEN", path.clone())]
                    .into_iter()
                    .collect(),
            })
        );
        let shown = format!("{configured:?}");
        assert!(shown.contains("reload"), "{shown}");
        assert!(!shown.contains(REQUIRED[1].1), "{shown}");
    }

    #[test]
    fn a_reloaded_messaging_token_follows_the_start_up_rules() {
        assert!(messaging_token(REQUIRED[1].1).is_ok());
        for bad in ["too-short", "with a space but long enough to pass 32"] {
            let reason = messaging_token(bad).unwrap_err();
            assert!(!reason.contains(bad), "{reason}");
        }
    }

    fn config(variables: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let variables: HashMap<String, String> = variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Config::from_lookup(|name| variables.get(name).cloned())
    }

    const REQUIRED: [(&str, &str); 5] = [
        ("PUSH_MESSAGE_SVC_URL", "http://message-svc:50051"),
        (
            "PUSH_MESSAGING_TOKEN",
            "messaging-token-of-the-config-tests",
        ),
        ("PUSH_REDIS_URL", "redis://:secret@redis:6379"),
        ("PUSH_AUTH_URL", "http://auth:8080/"),
        ("PUSH_TOKEN_AUDIENCE", "wss://push.example.com/v1/socket"),
    ];

    #[test]
    fn defaults_apply_when_only_the_urls_are_set() {
        let config = config(&REQUIRED).unwrap();
        assert_eq!(config.message_svc_url, "http://message-svc:50051");
        assert_eq!(
            config.redis,
            RedisTarget::Password {
                url: "redis://:secret@redis:6379".to_owned()
            }
        );
        assert_eq!(config.azure, None);
        assert_eq!(config.jwks_url(), "http://auth:8080/v1/auth/jwks");
        assert_eq!(config.token_audience, "wss://push.example.com/v1/socket");
        assert_eq!(config.listen_addr, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(config.health_addr, "0.0.0.0:8081".parse().unwrap());
        assert_eq!(config.heartbeat, Duration::from_secs(30));
        assert!(!config.groups, "groups are off unless switched on");
        assert_eq!(config.client_ip_header, None);
        assert_eq!(config.presence_grace, Duration::from_secs(10));
        assert!(!config.calls, "calls are off unless switched on");
        assert_eq!(config.call_attempts_per_hour, 30);
    }

    #[test]
    fn calls_are_switched_on_with_1_and_attempts_stay_within_1_to_1000() {
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_CALLS_ENABLED", "1"));
        variables.push(("PUSH_CALLS_ATTEMPTS_PER_HOUR", "1000"));
        let on = config(&variables).unwrap();
        assert!(on.calls);
        assert_eq!(on.call_attempts_per_hour, 1000);
        let output = format!("{on:?}");
        assert!(output.contains("calls: true"), "{output}");
        assert!(output.contains("call_attempts_per_hour: 1000"), "{output}");
        for value in ["true", "2"] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_CALLS_ENABLED", value));
            assert!(config(&variables).is_err(), "{value:?}");
        }
        for value in ["0", "1001", "-1", "many"] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_CALLS_ATTEMPTS_PER_HOUR", value));
            assert!(
                matches!(
                    config(&variables),
                    Err(ConfigError::Invalid {
                        name: "PUSH_CALLS_ATTEMPTS_PER_HOUR",
                        ..
                    })
                ),
                "{value:?}"
            );
        }
    }

    #[test]
    fn attachments_are_off_by_default_and_switched_on_with_true() {
        let defaults = config(&REQUIRED).unwrap();
        assert!(!defaults.attachments);
        assert_eq!(defaults.attachment_max_bytes, 10 * 1024 * 1024);
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_ATTACHMENTS_ENABLED", "true"));
        variables.push(("PUSH_ATTACHMENT_MAX_BYTES", "104857600"));
        let on = config(&variables).unwrap();
        assert!(on.attachments);
        assert_eq!(on.attachment_max_bytes, 104_857_600);
        let output = format!("{on:?}");
        assert!(output.contains("attachments: true"), "{output}");
        assert!(
            output.contains("attachment_max_bytes: 104857600"),
            "{output}"
        );
        for (value, expected) in [("false", false), ("", false), ("true", true)] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_ATTACHMENTS_ENABLED", value));
            assert_eq!(
                config(&variables).unwrap().attachments,
                expected,
                "{value:?}"
            );
        }
        for (name, value) in [
            ("PUSH_ATTACHMENTS_ENABLED", "1"),
            ("PUSH_ATTACHMENTS_ENABLED", "yes"),
            ("PUSH_ATTACHMENT_MAX_BYTES", "0"),
            ("PUSH_ATTACHMENT_MAX_BYTES", "104857601"),
            ("PUSH_ATTACHMENT_MAX_BYTES", "big"),
        ] {
            let mut variables = REQUIRED.to_vec();
            variables.push((name, value));
            assert!(
                matches!(config(&variables), Err(ConfigError::Invalid { name: n, .. }) if n == name),
                "{name}={value:?}"
            );
        }
    }

    #[test]
    fn concurrent_attachment_requests_are_capped_at_64_by_default() {
        assert_eq!(
            config(&REQUIRED)
                .unwrap()
                .attachment_max_concurrent_requests,
            64
        );
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS", "4096"));
        let configured = config(&variables).unwrap();
        assert_eq!(configured.attachment_max_concurrent_requests, 4096);
        assert!(
            format!("{configured:?}").contains("attachment_max_concurrent_requests: 4096"),
            "{configured:?}"
        );
        for value in ["0", "4097", "many"] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS", value));
            assert!(
                matches!(
                    config(&variables),
                    Err(ConfigError::Invalid {
                        name: "PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS",
                        ..
                    })
                ),
                "{value:?}"
            );
        }
    }

    #[test]
    fn every_form_of_download_is_taken_unless_fewer_are_listed() {
        let with = |value| {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_ATTACHMENT_DOWNLOAD_METHODS", value));
            config(&variables)
        };
        let all = config(&REQUIRED).unwrap().attachment_download_methods;
        assert_eq!(all, DownloadMethods::default());
        let fewer = with("token,header").unwrap().attachment_download_methods;
        assert!(fewer.token && fewer.header && !fewer.query);
        for value in ["", "cookie"] {
            let refused = with(value).unwrap_err().to_string();
            assert!(refused.contains("PUSH_ATTACHMENT_DOWNLOAD_METHODS"));
        }
    }

    #[test]
    fn the_client_ip_header_is_a_header_name() {
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_CLIENT_IP_HEADER", "X-Real-IP"));
        assert_eq!(
            config(&variables).unwrap().client_ip_header,
            Some(HeaderName::from_static("x-real-ip"))
        );
        variables.pop();
        variables.push(("PUSH_CLIENT_IP_HEADER", "not a header"));
        assert!(config(&variables).is_err());
    }

    #[test]
    fn groups_are_on_only_for_exactly_1() {
        for (value, expected) in [("1", true), ("0", false), ("", false)] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_GROUPS", value));
            assert_eq!(config(&variables).unwrap().groups, expected, "{value:?}");
        }
        for value in ["true", "yes", " 1"] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_GROUPS", value));
            assert!(config(&variables).is_err(), "{value:?}");
        }
    }

    #[test]
    fn debug_output_redacts_the_redis_url_and_the_token() {
        let output = format!("{:?}", config(&REQUIRED).unwrap());
        assert!(!output.contains("secret"), "{output}");
        assert!(!output.contains("messaging-token"), "{output}");
        assert!(output.contains("<redacted>"), "{output}");
    }

    #[test]
    fn the_messaging_token_must_be_fit_for_a_header_and_is_never_echoed() {
        for bad in ["too-short", "with a space but long enough to pass the 32"] {
            let mut variables = REQUIRED.to_vec();
            variables[1] = ("PUSH_MESSAGING_TOKEN", bad);
            let message = config(&variables).unwrap_err().to_string();
            assert!(message.contains("PUSH_MESSAGING_TOKEN"), "{message}");
            assert!(!message.contains(bad), "{message}");
        }
    }

    #[test]
    fn the_urls_and_the_audience_are_required() {
        for (index, (name, _)) in REQUIRED.iter().enumerate() {
            let mut variables = REQUIRED.to_vec();
            variables.remove(index);
            assert_eq!(
                config(&variables),
                Err(ConfigError::Missing(name)),
                "{name}"
            );
        }
        let mut variables = REQUIRED.to_vec();
        variables[3] = ("PUSH_AUTH_URL", "auth:8080");
        assert!(matches!(
            config(&variables),
            Err(ConfigError::Invalid {
                name: "PUSH_AUTH_URL",
                ..
            })
        ));
    }

    #[test]
    fn the_heartbeat_must_be_between_one_second_and_ten_minutes() {
        for (value, ok) in [
            ("1000", true),
            ("600000", true),
            ("999", false),
            ("600001", false),
        ] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_HEARTBEAT_MS", value));
            assert_eq!(config(&variables).is_ok(), ok, "{value}");
        }
    }

    #[test]
    fn the_presence_grace_is_set_within_two_minutes() {
        for (value, expected) in [
            ("0", Duration::ZERO),
            ("300", Duration::from_millis(300)),
            ("120000", Duration::from_secs(120)),
        ] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_PRESENCE_GRACE_MS", value));
            assert_eq!(config(&variables).unwrap().presence_grace, expected);
        }
        for value in ["120001", "-1", "ten"] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_PRESENCE_GRACE_MS", value));
            assert!(
                matches!(
                    config(&variables),
                    Err(ConfigError::Invalid {
                        name: "PUSH_PRESENCE_GRACE_MS",
                        ..
                    })
                ),
                "{value:?}"
            );
        }
    }

    #[test]
    fn dev_identities_are_gone_and_asking_for_them_is_refused() {
        for value in ["0", ""] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_DEV_AUTH", value));
            assert!(config(&variables).is_ok(), "{value:?}");
        }
        for value in ["1", "true", "yes"] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_DEV_AUTH", value));
            assert!(
                matches!(
                    config(&variables),
                    Err(ConfigError::Invalid {
                        name: "PUSH_DEV_AUTH",
                        ..
                    })
                ),
                "{value:?}"
            );
        }
    }
}
