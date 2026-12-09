//! Configuration from environment variables.
//!
//! Application keys also accept `_FILE` alternatives, read at startup through
//! `push_credentials`; with `PUSH_SECRET_RELOAD=true` their files are also read again
//! while the service runs (see `secrets`). See `docs/deployment-configuration.md` for
//! formats and rotation.

use std::net::SocketAddr;

use axum::http::HeaderName;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use push_credentials::{AuthMode, AzureConfig, ConfigProblem, RedisTarget, azure_for};
use push_store::{DatabaseTarget, DatabaseVars, StoreOptions, postgres_auth};

use crate::agent_key::AgentKeySettings;
use crate::db::is_role_name;
use crate::entra::{EntraAppSettings, EntraSettings, Providers};
use crate::turn::TurnSettings;

/// How the service runs. Read from the environment by [`Config::from_env`]:
///
/// | Variable | Meaning | Default |
/// |---|---|---|
/// | `PUSH_POSTGRES_AUTH` | `password` or `azure-entra` (Microsoft Entra ID tokens, spec 2026-10-18) | `password` |
/// | `PUSH_DATABASE_URL` | password mode: Postgres URL of the `push_auth` database, as its owner | required |
/// | `PUSH_DATABASE_HOST`, `_PORT`, `_NAME`, `_USER`, `_CA_FILE` | Entra mode: the server, port (`5432`), database (`push_auth`), the principal's role and an optional CA bundle | host and user required |
/// | `PUSH_REDIS_AUTH` | `password` or `azure-entra` | `password` |
/// | `PUSH_REDIS_URL` | rate limits; password mode `redis://:password@host:6379`, Entra mode `rediss://host:port` | required |
/// | `PUSH_REDIS_USER`, `PUSH_REDIS_CA_FILE` | Entra mode: the ACL user (default: the token's `oid`) and an optional CA bundle | none |
/// | `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_FEDERATED_TOKEN_FILE`, `AZURE_AUTHORITY_HOST` | Entra mode: the identity (workload identity with the token file, else managed identity) | set by the AKS webhook |
/// | `PUSH_RUN_MIGRATIONS` | `true` or `false`: migrate and grant at start-up (else `push-auth migrate` does) | `true` |
/// | `PUSH_AUTH_PUBLIC_URL` | base URL of email links, `https://api.example.com` | required |
/// | `PUSH_AUTH_TOKEN_AUDIENCE` | the gateway's URL, the access tokens' `aud` | required |
/// | `PUSH_AUTH_SIGNING_KEY` | base64 of the 32-byte Ed25519 seed that signs access tokens | required |
/// | `PUSH_AUTH_LINK_KEY` | base64 of at least 32 bytes, the HMAC key of links and registration tokens | required |
/// | `PUSH_AUTH_CLIENT_IP_HEADER` | header with the client IP, set by the ingress (`x-real-ip`) | the peer address |
/// | `PUSH_AUTH_HASH_CONCURRENCY` | most password hashes at once (19 MiB each) | `2` |
/// | `PUSH_AUTH_HASH_QUEUE` | most requests waiting for a hash; more get a retryable 503 | `32` |
/// | `PUSH_HTTP_ADDR` | address of the API | `0.0.0.0:8080` |
/// | `PUSH_HEALTH_ADDR` | address of `/healthz` and `/readyz` | `0.0.0.0:8081` |
/// | `PUSH_DB_MAX_CONNECTIONS` | pool size, at least 1 | `10` |
/// | `PUSH_AUTH_WORKER_ROLE` | role the worker connects as: granted the outbox and the cleanups at start-up (or by `migrate`); a plain role name, or an Entra principal name in Entra mode | none |
/// | `PUSH_MESSAGE_SVC_URL` | Directory gRPC URL of message-svc, `http://host:50053` (plain `http://` only), asked whose profiles a caller may see; without it `GET /v1/users` answers 503 | none |
/// | `PUSH_DIRECTORY_TOKEN` | the token message-svc requires for its `Directory` API, 32 to 256 visible ASCII characters; required with `PUSH_MESSAGE_SVC_URL` | none |
/// | `PUSH_AUTH_PROVIDERS` | `password`, `entra`, `entra-app`, `agent-key`, `external`, comma-separated; `external` is the authenticator a binary of one's own passes to `serve_with`, and reads no `PUSH_ENTRA_*` | `password` |
/// | `PUSH_ENTRA_CLIENT_ID` | accepted audiences: the API registration's application id, optionally with its `api://` URI | required with `entra` or `entra-app` |
/// | `PUSH_ENTRA_ALLOWED_TENANTS` | exactly one of `common`, `organizations`, `consumers`, or tenant ids (GUIDs), comma-separated; `entra-app` requires explicit tenant GUIDs | required with either Entra provider |
/// | `PUSH_ENTRA_AUTHORITY_HOST` | the Entra ID host; `http://` only for loopback (tests) | `https://login.microsoftonline.com/` |
/// | `PUSH_ENTRA_REQUIRED_SCOPE` | the delegated scope `scp` must contain; `*` for any | `access_as_user` |
/// | `PUSH_ENTRA_REQUIRED_ROLE` | an app role `roles` must contain | none |
/// | `PUSH_ENTRA_ALLOWED_CLIENT_APPS` | client app ids allowed in `azp` | any |
/// | `PUSH_ENTRA_MAX_SESSION_HOURS` | maximum session age of an Entra-backed device, 1 to 720 | `24` |
/// | `PUSH_ENTRA_VALIDATOR_URL` | an external token validator for `entra` and `entra-app`: push-auth POSTs the token as `Authorization: Bearer` (with `Original-Uri`, `Original-Method`, `X-Forwarded-For` and the request id) and re-checks the returned claims instead of fetching Entra ID's keys; `https://`, or `http://` to a loopback host | built-in validation |
/// | `PUSH_ENTRA_VALIDATOR_TIMEOUT_MS` | the validator's time limit, 100 to 10000; only with the URL | `2000` |
/// | `PUSH_ENTRA_VALIDATOR_SECRET_FILE` | a file whose trimmed content (1 to 1024 visible ASCII characters) is sent as `X-Push-Validator-Secret`, read at start-up; only with the URL | none |
/// | `PUSH_ENTRA_VALIDATOR_PROTOCOL` | `json` (POST `{"provider": …}`, answer `{"claims": {…}}`) or `headers` (forward-auth: an empty POST, the claims in response headers; 401 and 403 refuse); only with the URL | `json` |
/// | `PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS` | static headers sent to the validator, such as `Return-All-Subject-Token-Claims: 1`: `Name: value` pairs separated by newlines or `;`, or a JSON object of strings; at most 32, values 1 to 1024 visible ASCII characters, never logged; push-auth's own headers are refused; only with the URL | none |
/// | `PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER` | the header carrying each sign-in attempt's request id (also logged with a refusal); set but empty sends none; only with the URL | `X-Request-Id` |
/// | `PUSH_ENTRA_VALIDATOR_CLAIM_HEADER_PREFIX` | `headers` protocol: the name prefix of response headers carrying a claim as text; only with the URL | `Subject-Token-Claim-` |
/// | `PUSH_ENTRA_VALIDATOR_ENCODED_CLAIM_HEADER_PREFIX` | `headers` protocol: the name prefix of response headers carrying a claim as base64 of UTF-8 text (it wins over a plain header of the same claim); set but empty reads none; only with the URL | `Subject-Token-Encoded-Claim-` |
/// | `PUSH_ENTRA_APP_REQUIRED_ROLE` | app-only role, independent of delegated-user policy | none |
/// | `PUSH_ENTRA_APP_ALLOWED_CLIENT_APPS` | app-only client ids (`azp`), comma-separated | any valid client id |
/// | `PUSH_ENTRA_APP_MAX_SESSION_HOURS` | app-only maximum session age, 1 to 720 | `24` |
/// | `PUSH_AUTH_AGENT_KEY_AUDIENCE` | with `agent-key`: the `aud` every key assertion must carry, 1 to 256 visible ASCII characters | `PUSH_AUTH_PUBLIC_URL` without a trailing `/` |
/// | `PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS` | with `agent-key`: maximum session age of a key-backed device, 1 to 720 | `24` |
/// | `PUSH_AGENTS_PER_USER` | active + unexpired pending agents per human owner, 0 to 100; 0 disables reservation/redemption | `2` |
/// | `PUSH_AUTH_ADMIN_TOKEN` | the admin API's bearer token, 32 to 256 visible ASCII characters; unset: no admin listener (spec 2026-10-19 D15) | none |
/// | `PUSH_AUTH_ADMIN_ADDR` | address of the admin listener; never expose it publicly | `0.0.0.0:8082` |
/// | `PUSH_SECRET_OVERLAP` | `true` or `false`: opt in to two simultaneous generations of the application secrets during a rollover; auth then accepts the `_SECONDARY` values below next to the primary ones and keeps issuing with the primary | `false` |
/// | `PUSH_SECRET_RELOAD` | `true` or `false`: read the application secrets' `_FILE`s again while running, so a rotation needs no restart (a mounted Secret's atomic update); every reloaded secret must then come from its `_FILE` | `false` |
/// | `PUSH_SECRET_RELOAD_INTERVAL_SECONDS` | reload only: how often the files are read, 1 to 3600 | `30` |
/// | `PUSH_AUTH_SIGNING_KEY_SECONDARY` | overlap only: base64 of the standby 32-byte Ed25519 seed; its public key is published in the JWKS and its tokens are accepted; must differ from the primary | required with overlap, refused without |
/// | `PUSH_AUTH_LINK_KEY_SECONDARY` | overlap only: base64 of the standby link HMAC key, at least 32 bytes; links signed with it are accepted; must differ from the primary | required with overlap, refused without |
/// | `PUSH_AUTH_ADMIN_TOKEN_SECONDARY` | overlap only: the standby admin bearer token, 32 to 256 visible ASCII characters, accepted next to the primary; must differ from it | required with overlap and an admin token, refused otherwise |
/// | `PUSH_TURN_MODE` | voice call relays: `internal`, `external` or `stun-only`; unset: `GET /v1/calls/ice-servers` answers `turn_unavailable` | none |
/// | `PUSH_TURN_TTL_SECONDS` | credential lifetime, 60 to 86400 | `600` |
/// | `PUSH_TURN_STUN_URLS` | comma-separated `stun:`/`stuns:` URLs listed first; required with `stun-only` | none |
/// | `PUSH_TURN_URLS` | `internal` and `external` `generic`: comma-separated `turn:`/`turns:` URLs | required there |
/// | `PUSH_TURN_PROVIDER` | `external`: `generic`, `cloudflare` or `twilio` | `generic` |
/// | `PUSH_TURN_SHARED_SECRET` | `internal` and `generic`: the TURN REST shared secret, at least 16 visible ASCII characters | required there |
/// | `PUSH_TURN_CLOUDFLARE_KEY_ID`, `PUSH_TURN_CLOUDFLARE_TOKEN` | `cloudflare`: the TURN key id and its API token | required there |
/// | `PUSH_TURN_TWILIO_ACCOUNT_SID`, `PUSH_TURN_TWILIO_TOKEN` | `twilio`: the account SID and auth token | required there |
///
/// The TURN secrets also accept `_FILE` alternatives.
///
/// `http://` public URLs and `ws://` audiences are accepted only for local hosts
/// (`localhost`, `127.0.0.1`, `*.local`, `*.localhost`, `*.test`), like the chart's guard.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub database: DatabaseTarget,
    pub redis: RedisTarget,
    /// The identity, when a datastore uses Entra ID.
    pub azure: Option<AzureConfig>,
    pub run_migrations: bool,
    pub public_url: String,
    pub token_audience: String,
    pub signing_key: Vec<u8>,
    pub link_key: Vec<u8>,
    /// Overlap only: the standby signing key, which tokens are also accepted and published for.
    pub signing_key_secondary: Option<Vec<u8>>,
    /// Overlap only: the standby link key.
    pub link_key_secondary: Option<Vec<u8>>,
    pub client_ip_header: Option<HeaderName>,
    pub hash_concurrency: usize,
    pub hash_queue: usize,
    pub http_addr: SocketAddr,
    pub health_addr: SocketAddr,
    pub store: StoreOptions,
    pub worker_role: Option<String>,
    pub message_svc_url: Option<String>,
    pub directory_token: Option<String>,
    /// The ways to sign in.
    pub providers: Providers,
    /// Common Entra token settings for either provider; delegated policy is used only by `entra`.
    pub entra: Option<EntraSettings>,
    /// App-only sign-in policy, read only with explicit `entra-app` opt-in.
    pub entra_app: Option<EntraAppSettings>,
    /// Key sign-in policy, read only with explicit `agent-key` opt-in.
    pub agent_key: Option<AgentKeySettings>,
    /// Maximum active + unexpired pending agents per human owner (0 disables enrollment).
    pub agents_per_user: u32,
    /// The admin API's bearer token; without it there is no admin listener.
    pub admin_token: Option<String>,
    /// Overlap only: the standby admin token, required with `admin_token`.
    pub admin_token_secondary: Option<String>,
    /// Where the admin listener listens.
    pub admin_addr: SocketAddr,
    /// Voice call relays (TURN); none: `GET /v1/calls/ice-servers` answers unavailable.
    pub turn: Option<TurnSettings>,
    /// Runtime reload of the secrets' files (`PUSH_SECRET_RELOAD`); none: read once.
    pub reload: Option<push_credentials::ReloadSettings>,
}

/// The secrets auth-svc can reload from their files at run time.
pub(crate) const RELOADABLE: [&str; 8] = [
    "PUSH_AUTH_SIGNING_KEY",
    "PUSH_AUTH_SIGNING_KEY_SECONDARY",
    "PUSH_AUTH_LINK_KEY",
    "PUSH_AUTH_LINK_KEY_SECONDARY",
    "PUSH_AUTH_ADMIN_TOKEN",
    "PUSH_AUTH_ADMIN_TOKEN_SECONDARY",
    "PUSH_DIRECTORY_TOKEN",
    "PUSH_TURN_SHARED_SECRET",
];

impl std::fmt::Debug for Config {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Config")
            .field("database", &self.database)
            .field("redis", &self.redis)
            .field("azure", &self.azure)
            .field("run_migrations", &self.run_migrations)
            .field("public_url", &self.public_url)
            .field("token_audience", &self.token_audience)
            .field("signing_key", &"<redacted>")
            .field("link_key", &"<redacted>")
            .field(
                "signing_key_secondary",
                &self.signing_key_secondary.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "link_key_secondary",
                &self.link_key_secondary.as_ref().map(|_| "<redacted>"),
            )
            .field("client_ip_header", &self.client_ip_header)
            .field("hash_concurrency", &self.hash_concurrency)
            .field("hash_queue", &self.hash_queue)
            .field("http_addr", &self.http_addr)
            .field("health_addr", &self.health_addr)
            .field("store", &self.store)
            .field("worker_role", &self.worker_role)
            .field("message_svc_url", &self.message_svc_url)
            .field(
                "directory_token",
                &self.directory_token.as_ref().map(|_| "<redacted>"),
            )
            .field("providers", &self.providers)
            .field("entra", &self.entra)
            .field("entra_app", &self.entra_app)
            .field("agent_key", &self.agent_key)
            .field("agents_per_user", &self.agents_per_user)
            .field(
                "admin_token",
                &self.admin_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "admin_token_secondary",
                &self.admin_token_secondary.as_ref().map(|_| "<redacted>"),
            )
            .field("admin_addr", &self.admin_addr)
            .field("turn", &self.turn)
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
        let store = StoreOptions {
            max_connections: parsed(&lookup, "PUSH_DB_MAX_CONNECTIONS", 10)?,
            ..StoreOptions::default()
        };
        store.validate().map_err(|reason| ConfigError::Invalid {
            name: "PUSH_DB_MAX_CONNECTIONS",
            value: store.max_connections.to_string(),
            reason,
        })?;
        let lookup_dyn: &dyn Fn(&str) -> Option<String> = &lookup;
        let mode = postgres_auth(lookup_dyn).map_err(problem)?;
        let database =
            DatabaseTarget::from_lookup(lookup_dyn, mode, &DatabaseVars::own("push_auth"), None)
                .map_err(problem)?;
        let redis = RedisTarget::from_lookup(lookup_dyn).map_err(problem)?;
        let azure = azure_for(lookup_dyn, &[database.mode(), redis.mode()]).map_err(problem)?;
        let run_migrations = flag(&lookup, "PUSH_RUN_MIGRATIONS", true)?;
        let overlap = push_credentials::secret_overlap(&lookup).map_err(problem)?;
        let public_url = required("PUSH_AUTH_PUBLIC_URL")?;
        check_url(&public_url, "https://", "http://").map_err(|reason| ConfigError::Invalid {
            name: "PUSH_AUTH_PUBLIC_URL",
            value: public_url.clone(),
            reason,
        })?;
        let token_audience = required("PUSH_AUTH_TOKEN_AUDIENCE")?;
        check_url(&token_audience, "wss://", "ws://").map_err(|reason| ConfigError::Invalid {
            name: "PUSH_AUTH_TOKEN_AUDIENCE",
            value: token_audience.clone(),
            reason,
        })?;
        let signing_key = signing_seed(
            &push_credentials::required_application_secret(&lookup, "PUSH_AUTH_SIGNING_KEY")
                .map_err(problem)?,
        )
        .map_err(|reason| redacted("PUSH_AUTH_SIGNING_KEY", reason))?;
        let link_key = link_secret(
            &push_credentials::required_application_secret(&lookup, "PUSH_AUTH_LINK_KEY")
                .map_err(problem)?,
        )
        .map_err(|reason| redacted("PUSH_AUTH_LINK_KEY", reason))?;
        let signing_key_secondary = secondary_key(
            &lookup,
            overlap,
            ("PUSH_AUTH_SIGNING_KEY", &signing_key),
            "PUSH_AUTH_SIGNING_KEY_SECONDARY",
            signing_seed,
        )?;
        let link_key_secondary = secondary_key(
            &lookup,
            overlap,
            ("PUSH_AUTH_LINK_KEY", &link_key),
            "PUSH_AUTH_LINK_KEY_SECONDARY",
            link_secret,
        )?;
        let client_ip_header =
            match lookup("PUSH_AUTH_CLIENT_IP_HEADER").filter(|v| !v.is_empty()) {
                None => None,
                Some(value) => Some(HeaderName::try_from(value.as_str()).map_err(|_| {
                    ConfigError::Invalid {
                        name: "PUSH_AUTH_CLIENT_IP_HEADER",
                        value: value.clone(),
                        reason: "not a valid header name".to_owned(),
                    }
                })?),
            };
        let hash_concurrency: usize = parsed(&lookup, "PUSH_AUTH_HASH_CONCURRENCY", 2)?;
        if hash_concurrency == 0 {
            return Err(ConfigError::Invalid {
                name: "PUSH_AUTH_HASH_CONCURRENCY",
                value: "0".to_owned(),
                reason: "must be at least 1".to_owned(),
            });
        }
        let worker_role = worker_role(&lookup, mode)?;
        let message_svc_url = lookup("PUSH_MESSAGE_SVC_URL").filter(|v| !v.is_empty());
        if let Some(url) = &message_svc_url {
            if !url.starts_with("http://") {
                return Err(ConfigError::Invalid {
                    name: "PUSH_MESSAGE_SVC_URL",
                    value: url.clone(),
                    reason: "must start with http:// (auth-svc speaks plain gRPC to \
                             message-svc inside the cluster and is built without TLS)"
                        .to_owned(),
                });
            }
        }
        let directory_token = push_credentials::application_secret(&lookup, "PUSH_DIRECTORY_TOKEN")
            .map_err(problem)?;
        match (&message_svc_url, &directory_token) {
            (Some(_), None) => return Err(ConfigError::Missing("PUSH_DIRECTORY_TOKEN")),
            (None, Some(_)) => return Err(ConfigError::Missing("PUSH_MESSAGE_SVC_URL")),
            _ => {}
        }
        if let Some(token) = &directory_token {
            bearer_token(token).map_err(|reason| redacted("PUSH_DIRECTORY_TOKEN", reason))?;
        }
        let providers_value = lookup("PUSH_AUTH_PROVIDERS");
        let providers = Providers::parse(providers_value.as_deref()).map_err(|reason| {
            ConfigError::Invalid {
                name: "PUSH_AUTH_PROVIDERS",
                value: providers_value.clone().unwrap_or_default(),
                reason,
            }
        })?;
        // The PUSH_ENTRA_* variables are read only with the provider.
        let entra = if providers.entra || providers.entra_app {
            Some(EntraSettings::from_lookup(&|name| {
                if !providers.entra {
                    match name {
                        "PUSH_ENTRA_REQUIRED_SCOPE" => return Some("*".to_owned()),
                        "PUSH_ENTRA_REQUIRED_ROLE"
                        | "PUSH_ENTRA_ALLOWED_CLIENT_APPS"
                        | "PUSH_ENTRA_MAX_SESSION_HOURS" => return None,
                        _ => {}
                    }
                }
                lookup_dyn(name)
            })?)
        } else {
            None
        };
        let entra_app = if providers.entra_app {
            if !matches!(
                entra.as_ref().map(|settings| &settings.tenants),
                Some(crate::entra::Tenants::Ids(_))
            ) {
                return Err(ConfigError::Invalid {
                    name: "PUSH_ENTRA_ALLOWED_TENANTS",
                    value: lookup("PUSH_ENTRA_ALLOWED_TENANTS").unwrap_or_default(),
                    reason: "entra-app requires an explicit list of tenant GUIDs".to_owned(),
                });
            }
            Some(EntraAppSettings::from_lookup(lookup_dyn)?)
        } else {
            None
        };
        let agent_key = if providers.agent_key {
            Some(AgentKeySettings::from_lookup(lookup_dyn, &public_url)?)
        } else {
            None
        };
        let agents_value = lookup("PUSH_AGENTS_PER_USER").unwrap_or_else(|| "2".to_owned());
        let agents_per_user = agents_value
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|count| *count <= 100)
            .ok_or_else(|| ConfigError::Invalid {
                name: "PUSH_AGENTS_PER_USER",
                value: agents_value,
                reason: "use a whole number from 0 to 100".to_owned(),
            })?;
        let admin_token = push_credentials::application_secret(&lookup, "PUSH_AUTH_ADMIN_TOKEN")
            .map_err(problem)?;
        if let Some(token) = &admin_token {
            bearer_token(token).map_err(|reason| redacted("PUSH_AUTH_ADMIN_TOKEN", reason))?;
        }
        let admin_token_secondary = push_credentials::secondary_application_secret(
            &lookup,
            "PUSH_AUTH_ADMIN_TOKEN",
            "PUSH_AUTH_ADMIN_TOKEN_SECONDARY",
            overlap,
            admin_token.is_some(),
        )
        .map_err(problem)?;
        if let Some(secondary) = &admin_token_secondary {
            bearer_token(secondary)
                .and_then(|()| differs(admin_token.as_deref(), secondary.as_str()))
                .map_err(|reason| redacted("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", reason))?;
        }
        let turn = TurnSettings::from_lookup(lookup_dyn)?;
        let reload = push_credentials::secret_reload(lookup_dyn, &RELOADABLE).map_err(problem)?;
        Ok(Self {
            database,
            redis,
            azure,
            run_migrations,
            public_url,
            token_audience,
            signing_key,
            link_key,
            signing_key_secondary,
            link_key_secondary,
            client_ip_header,
            hash_concurrency,
            hash_queue: parsed(&lookup, "PUSH_AUTH_HASH_QUEUE", 32)?,
            http_addr: parsed(&lookup, "PUSH_HTTP_ADDR", ([0, 0, 0, 0], 8080).into())?,
            health_addr: parsed(&lookup, "PUSH_HEALTH_ADDR", ([0, 0, 0, 0], 8081).into())?,
            store,
            worker_role,
            message_svc_url,
            directory_token,
            providers,
            entra,
            entra_app,
            agent_key,
            agents_per_user,
            admin_token,
            admin_token_secondary,
            admin_addr: parsed(&lookup, "PUSH_AUTH_ADMIN_ADDR", ([0, 0, 0, 0], 8082).into())?,
            turn,
            reload,
        })
    }
}

/// `PUSH_AUTH_SIGNING_KEY` and its standby: base64 of a 32-byte Ed25519 seed.
pub(crate) fn signing_seed(value: &str) -> Result<Vec<u8>, String> {
    let seed = decode_key(value)?;
    if seed.len() != 32 {
        return Err("must be base64 of a 32-byte Ed25519 seed".to_owned());
    }
    Ok(seed)
}

/// `PUSH_AUTH_LINK_KEY` and its standby: base64 of at least 32 bytes.
pub(crate) fn link_secret(value: &str) -> Result<Vec<u8>, String> {
    let key = decode_key(value)?;
    if key.len() < 32 {
        return Err("must be base64 of at least 32 bytes".to_owned());
    }
    Ok(key)
}

/// The admin and directory tokens: 32 to 256 visible ASCII characters.
pub(crate) fn bearer_token(value: &str) -> Result<(), String> {
    if (32..=256).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(())
    } else {
        Err("use 32 to 256 visible ASCII characters".to_owned())
    }
}

/// A standby must differ from its primary.
pub(crate) fn differs<T: PartialEq + ?Sized>(
    primary: Option<&T>,
    secondary: &T,
) -> Result<(), String> {
    if primary == Some(secondary) {
        Err("must differ from the primary".to_owned())
    } else {
        Ok(())
    }
}

/// A key variable, base64-decoded; the value is never shown.
fn decode_key(value: &str) -> Result<Vec<u8>, String> {
    STANDARD
        .decode(value.trim())
        .map_err(|_| "not valid base64".to_owned())
}

/// The standby of the key `primary` checked by `check`: required with `overlap`, refused
/// without it, and different from the primary.
fn secondary_key(
    lookup: &impl Fn(&str) -> Option<String>,
    overlap: bool,
    (primary, primary_value): (&'static str, &[u8]),
    secondary: &'static str,
    check: fn(&str) -> Result<Vec<u8>, String>,
) -> Result<Option<Vec<u8>>, ConfigError> {
    push_credentials::secondary_application_secret(lookup, primary, secondary, overlap, true)
        .map_err(problem)?
        .map(|value| {
            let key = check(&value)?;
            differs(Some(primary_value), &key[..])?;
            Ok(key)
        })
        .transpose()
        .map_err(|reason| redacted(secondary, reason))
}

/// Checks a public URL: `secure` scheme, or `local` only for a local host.
fn check_url(url: &str, secure: &str, local: &str) -> Result<(), String> {
    // No userinfo or backslashes: either could make the host check read the wrong host.
    if url.contains(['@', '\\']) {
        return Err("must be a plain URL with a host, without user info".to_owned());
    }
    let rest = if let Some(rest) = url.strip_prefix(secure) {
        rest
    } else if let Some(rest) = url.strip_prefix(local) {
        if !is_local_host(host_of(rest)) {
            return Err(format!(
                "{local} is only for local hosts (localhost, *.local, *.localhost, *.test); use {secure}"
            ));
        }
        rest
    } else {
        return Err(format!("must start with {secure}"));
    };
    let host = host_of(rest);
    if host.is_empty() || url.contains(['?', '#', ' ']) {
        return Err("must be a plain URL with a host, without query or fragment".to_owned());
    }
    Ok(())
}

/// The host of `rest`, the URL after its scheme: up to the port or path.
fn host_of(rest: &str) -> &str {
    let authority = rest.split('/').next().unwrap_or_default();
    match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => authority,
    }
}

fn is_local_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
        || [".local", ".localhost", ".test"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

/// An invalid secret variable; the value is never shown.
/// What `push-auth migrate` reads: the database variables, the identity,
/// `PUSH_DATABASE_RUNTIME_ROLE` (granted the use of the `auth` schema) and
/// `PUSH_AUTH_WORKER_ROLE` (granted the worker's narrow access, as at start-up).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateConfig {
    pub database: DatabaseTarget,
    pub azure: Option<AzureConfig>,
    pub runtime_role: Option<String>,
    pub worker_role: Option<String>,
}

impl MigrateConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let lookup_dyn: &dyn Fn(&str) -> Option<String> = &lookup;
        let mode = postgres_auth(lookup_dyn).map_err(problem)?;
        let database =
            DatabaseTarget::from_lookup(lookup_dyn, mode, &DatabaseVars::own("push_auth"), None)
                .map_err(problem)?;
        let azure = azure_for(lookup_dyn, &[database.mode()]).map_err(problem)?;
        Ok(Self {
            database,
            azure,
            runtime_role: runtime_role(&lookup)?,
            worker_role: worker_role(&lookup, mode)?,
        })
    }
}

/// `PUSH_AUTH_WORKER_ROLE`: a plain role name in password mode (as before), an Entra
/// principal name in Entra mode; unset is `None`.
fn worker_role(
    lookup: &impl Fn(&str) -> Option<String>,
    mode: AuthMode,
) -> Result<Option<String>, ConfigError> {
    let Some(role) = lookup("PUSH_AUTH_WORKER_ROLE").filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let (valid, reason) = match mode {
        AuthMode::Password => (
            is_role_name(&role),
            "a role name: lower-case letters, digits and _, not starting with a digit",
        ),
        AuthMode::AzureEntra => (
            push_store::is_principal_name(&role),
            "an Entra principal name: 1 to 63 ASCII letters, digits, _ - . or @",
        ),
    };
    if valid {
        Ok(Some(role))
    } else {
        Err(ConfigError::Invalid {
            name: "PUSH_AUTH_WORKER_ROLE",
            value: role,
            reason: reason.to_owned(),
        })
    }
}

/// `PUSH_DATABASE_RUNTIME_ROLE`: a principal name, or unset.
fn runtime_role(lookup: &impl Fn(&str) -> Option<String>) -> Result<Option<String>, ConfigError> {
    match lookup("PUSH_DATABASE_RUNTIME_ROLE").filter(|role| !role.trim().is_empty()) {
        None => Ok(None),
        Some(role) if push_store::is_principal_name(role.trim()) => {
            Ok(Some(role.trim().to_owned()))
        }
        Some(role) => Err(ConfigError::Invalid {
            name: "PUSH_DATABASE_RUNTIME_ROLE",
            value: role,
            reason: "expected 1 to 63 ASCII letters, digits, _ - . or @".to_owned(),
        }),
    }
}

/// A datastore or identity variable that is missing or invalid; values are never shown.
pub(crate) fn problem(problem: ConfigProblem) -> ConfigError {
    match problem {
        ConfigProblem::Missing(name) => ConfigError::Missing(name),
        ConfigProblem::Invalid { name, reason } => redacted(name, reason),
    }
}

/// `true` or `false`; `default` when unset or empty.
fn flag(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: bool,
) -> Result<bool, ConfigError> {
    match lookup(name).as_deref().map(str::trim) {
        None | Some("") => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(ConfigError::Invalid {
            name,
            value: other.to_owned(),
            reason: "expected true or false".to_owned(),
        }),
    }
}

pub(crate) fn redacted(name: &'static str, reason: String) -> ConfigError {
    ConfigError::Invalid {
        name,
        value: "<redacted>".to_owned(),
        reason,
    }
}

/// A variable parsed as `T`, or `default` when it is unset or empty.
fn parsed<T>(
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn config(variables: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let variables: HashMap<String, String> = variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Config::from_lookup(|name| variables.get(name).cloned())
    }

    /// base64 of 32 bytes of 0x07 and of 0x09.
    const SIGNING_KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
    const LINK_KEY: &str = "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk=";

    const REQUIRED: [(&str, &str); 6] = [
        ("PUSH_DATABASE_URL", "postgres://user:hunter2@db/push_auth"),
        ("PUSH_REDIS_URL", "redis://:hunter2@redis:6379"),
        ("PUSH_AUTH_PUBLIC_URL", "https://api.example.com"),
        (
            "PUSH_AUTH_TOKEN_AUDIENCE",
            "wss://api.example.com/v1/socket",
        ),
        ("PUSH_AUTH_SIGNING_KEY", SIGNING_KEY),
        ("PUSH_AUTH_LINK_KEY", LINK_KEY),
    ];

    fn with(name: &'static str, value: &'static str) -> Vec<(&'static str, &'static str)> {
        let mut variables = REQUIRED.to_vec();
        variables.retain(|(key, _)| *key != name);
        variables.push((name, value));
        variables
    }

    #[test]
    fn defaults_apply_when_only_the_required_variables_are_set() {
        let config = config(&REQUIRED).unwrap();
        assert_eq!(config.signing_key, [7; 32]);
        assert_eq!(config.link_key, [9; 32]);
        assert_eq!(config.http_addr, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(config.health_addr, "0.0.0.0:8081".parse().unwrap());
        assert_eq!(config.hash_concurrency, 2);
        assert_eq!(config.hash_queue, 32);
        assert_eq!(config.client_ip_header, None);
        assert_eq!(config.store, StoreOptions::default());
        assert_eq!(config.worker_role, None);
        assert_eq!(config.message_svc_url, None);
        assert_eq!(config.directory_token, None);
    }

    #[test]
    fn mounted_application_keys_match_direct_values_and_fail_closed() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("auth-mounted-keys-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("key");
        let path_text = path.to_str().unwrap();
        for (name, value) in [
            ("PUSH_AUTH_SIGNING_KEY", SIGNING_KEY),
            ("PUSH_AUTH_LINK_KEY", LINK_KEY),
            (
                "PUSH_DIRECTORY_TOKEN",
                "directory-token-of-the-config-tests",
            ),
            (
                "PUSH_AUTH_ADMIN_TOKEN",
                "admin-token-of-the-configuration-tests",
            ),
        ] {
            let mut direct = REQUIRED.to_vec();
            direct.retain(|(key, _)| *key != name);
            direct.push((name, value));
            if name == "PUSH_DIRECTORY_TOKEN" {
                direct.push(("PUSH_MESSAGE_SVC_URL", "http://message:50053"));
            }
            let expected = config(&direct).unwrap();
            let file_name = format!("{name}_FILE");
            let mut mounted = direct.clone();
            mounted.retain(|(key, _)| *key != name);
            mounted.push((&file_name, path_text));
            std::fs::write(&path, format!("{value}\r\n")).unwrap();
            assert_eq!(config(&mounted).unwrap(), expected, "{name}");
            mounted.push((name, value));
            let error = config(&mounted).unwrap_err();
            assert!(!format!("{error:?} {error}").contains(value));
            mounted.pop();
            for content in ["", "\r\n", "sensitive-invalid-content", " leading-space\n"] {
                std::fs::write(&path, content).unwrap();
                let error = config(&mounted).unwrap_err();
                assert!(!format!("{error:?} {error}").contains("sensitive-invalid-content"));
            }
            std::fs::remove_file(&path).unwrap();
            assert!(config(&mounted).is_err(), "missing {name} file");
            std::fs::create_dir(&path).unwrap();
            assert!(config(&mounted).is_err(), "unreadable {name} directory");
            std::fs::remove_dir(&path).unwrap();
            std::fs::write(&path, [0xff, 0xfe]).unwrap();
            assert!(config(&mounted).is_err(), "invalid UTF-8");
            std::fs::remove_file(&path).unwrap();
        }
        std::fs::remove_dir(&directory).unwrap();
        assert!(config(&REQUIRED).unwrap().admin_token.is_none());
    }

    #[test]
    fn every_required_variable_is_required() {
        for (index, (name, _)) in REQUIRED.iter().enumerate() {
            let mut variables = REQUIRED.to_vec();
            variables.remove(index);
            assert_eq!(config(&variables), Err(ConfigError::Missing(name)));
        }
    }

    #[test]
    fn optional_settings_can_be_set() {
        let mut variables = with("PUSH_AUTH_PUBLIC_URL", "https://push.test");
        variables.extend([
            ("PUSH_AUTH_CLIENT_IP_HEADER", "X-Real-IP"),
            ("PUSH_AUTH_HASH_CONCURRENCY", "4"),
            ("PUSH_AUTH_HASH_QUEUE", "8"),
            ("PUSH_HTTP_ADDR", "127.0.0.1:7000"),
            ("PUSH_DB_MAX_CONNECTIONS", "3"),
            ("PUSH_AUTH_WORKER_ROLE", "push_worker"),
        ]);
        let config = config(&variables).unwrap();
        assert_eq!(
            config.client_ip_header,
            Some(HeaderName::from_static("x-real-ip"))
        );
        assert_eq!(config.hash_concurrency, 4);
        assert_eq!(config.hash_queue, 8);
        assert_eq!(config.http_addr, "127.0.0.1:7000".parse().unwrap());
        assert_eq!(config.store.max_connections, 3);
        assert_eq!(config.worker_role.as_deref(), Some("push_worker"));
    }

    #[test]
    fn plain_http_and_ws_are_for_local_hosts_only() {
        let mut variables = with("PUSH_AUTH_PUBLIC_URL", "http://push.local");
        variables.retain(|(name, _)| *name != "PUSH_AUTH_TOKEN_AUDIENCE");
        variables.push(("PUSH_AUTH_TOKEN_AUDIENCE", "ws://push.local:8080/v1/socket"));
        let local = config(&variables);
        assert!(local.is_ok(), "{local:?}");
        assert!(config(&with("PUSH_AUTH_PUBLIC_URL", "http://localhost:8080")).is_ok());
        for (name, value) in [
            ("PUSH_AUTH_PUBLIC_URL", "http://api.example.com"),
            ("PUSH_AUTH_PUBLIC_URL", "ftp://api.example.com"),
            ("PUSH_AUTH_PUBLIC_URL", "https://api.example.com/?x=1"),
            ("PUSH_AUTH_PUBLIC_URL", "https://"),
            ("PUSH_AUTH_PUBLIC_URL", "https://evil.com\\.test"),
            ("PUSH_AUTH_PUBLIC_URL", "https://user@evil.com"),
            ("PUSH_AUTH_PUBLIC_URL", "http://evil.com@push.test"),
            ("PUSH_AUTH_TOKEN_AUDIENCE", "ws://api.example.com/v1/socket"),
            (
                "PUSH_AUTH_TOKEN_AUDIENCE",
                "https://api.example.com/v1/socket",
            ),
        ] {
            assert!(
                matches!(config(&with(name, value)), Err(ConfigError::Invalid { name: n, .. }) if n == name),
                "{name}={value}"
            );
        }
    }

    #[test]
    fn bad_keys_fail_start_up_without_showing_them() {
        for (name, value) in [
            ("PUSH_AUTH_SIGNING_KEY", "not base64!"),
            ("PUSH_AUTH_SIGNING_KEY", "AAAA"),
            (
                "PUSH_AUTH_LINK_KEY",
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            ),
        ] {
            let message = config(&with(name, value)).unwrap_err().to_string();
            assert!(message.contains(name), "{message}");
            assert!(!message.contains(value), "{message}");
        }
    }

    #[test]
    fn urls_and_keys_never_show_in_errors_or_debug_output() {
        let message = config(&with("PUSH_DATABASE_URL", "mysql://user:hunter2@db/x"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("PUSH_DATABASE_URL") && !message.contains("hunter2"));
        let message = config(&with("PUSH_REDIS_URL", "http://:hunter2@redis:6379"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("PUSH_REDIS_URL") && !message.contains("hunter2"));
        let shown = format!("{:?}", config(&REQUIRED).unwrap());
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(!shown.contains("[7, 7"), "{shown}");
        assert!(shown.contains("https://api.example.com"), "{shown}");
    }

    #[test]
    fn entra_mode_needs_the_parts_and_accepts_principal_names() {
        let mut variables = REQUIRED.to_vec();
        variables.retain(|(name, _)| *name != "PUSH_DATABASE_URL");
        variables.extend([
            ("PUSH_POSTGRES_AUTH", "azure-entra"),
            ("PUSH_DATABASE_HOST", "pg.example.net"),
            ("PUSH_DATABASE_USER", "push-auth-id"),
            ("PUSH_AUTH_WORKER_ROLE", "push-worker-id"),
        ]);
        let entra = config(&variables).unwrap();
        assert!(
            matches!(entra.database, DatabaseTarget::Entra(ref database) if database.name == "push_auth")
        );
        assert_eq!(entra.worker_role.as_deref(), Some("push-worker-id"));
        assert!(
            entra.azure.is_some(),
            "the identity is read (managed identity here)"
        );
        // Password mode keeps the plain role names it always accepted.
        assert!(matches!(
            config(&with("PUSH_AUTH_WORKER_ROLE", "push-worker-id")),
            Err(ConfigError::Invalid {
                name: "PUSH_AUTH_WORKER_ROLE",
                ..
            })
        ));
    }

    #[test]
    fn the_worker_role_must_be_a_plain_role_name() {
        for role in ["Push", "push-worker", "w\"; drop", "1w"] {
            assert!(
                matches!(
                    config(&with("PUSH_AUTH_WORKER_ROLE", role)),
                    Err(ConfigError::Invalid {
                        name: "PUSH_AUTH_WORKER_ROLE",
                        ..
                    })
                ),
                "{role}"
            );
        }
    }

    #[test]
    fn message_svc_comes_with_its_directory_token_and_plain_http() {
        let token = "d1rectory-d1rectory-d1rectory-d1rectory-";
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_MESSAGE_SVC_URL", "http://message-svc:50051"));
        variables.push(("PUSH_DIRECTORY_TOKEN", token));
        let configured = config(&variables).unwrap();
        assert_eq!(
            configured.message_svc_url.as_deref(),
            Some("http://message-svc:50051")
        );
        assert_eq!(configured.directory_token.as_deref(), Some(token));
        assert!(!format!("{configured:?}").contains(token));

        assert_eq!(
            config(&with("PUSH_MESSAGE_SVC_URL", "http://message-svc:50051")),
            Err(ConfigError::Missing("PUSH_DIRECTORY_TOKEN"))
        );
        assert_eq!(
            config(&with("PUSH_DIRECTORY_TOKEN", token)),
            Err(ConfigError::Missing("PUSH_MESSAGE_SVC_URL"))
        );
        let mut tls = variables.clone();
        tls[REQUIRED.len()] = ("PUSH_MESSAGE_SVC_URL", "https://message-svc:50051");
        assert!(matches!(
            config(&tls),
            Err(ConfigError::Invalid {
                name: "PUSH_MESSAGE_SVC_URL",
                ..
            })
        ));
        let mut short = variables;
        short[REQUIRED.len() + 1] = ("PUSH_DIRECTORY_TOKEN", "too-short");
        let message = config(&short).unwrap_err().to_string();
        assert!(message.contains("PUSH_DIRECTORY_TOKEN"), "{message}");
        assert!(!message.contains("too-short"), "{message}");
    }

    #[test]
    fn zero_hash_concurrency_is_refused() {
        assert!(config(&with("PUSH_AUTH_HASH_CONCURRENCY", "0")).is_err());
    }

    #[test]
    fn app_sign_in_is_explicit_and_requires_bounded_tenants() {
        assert!(Providers::parse(Some("entra-app")).is_ok());
        let mut variables = REQUIRED.to_vec();
        variables.extend([
            ("PUSH_AUTH_PROVIDERS", "entra-app"),
            (
                "PUSH_ENTRA_CLIENT_ID",
                "11111111-0000-4000-8000-000000000001",
            ),
            (
                "PUSH_ENTRA_ALLOWED_TENANTS",
                "33333333-0000-4000-8000-000000000003",
            ),
        ]);
        assert!(config(&variables).is_ok());
        let configured = config(&variables).unwrap();
        assert!(!configured.providers.entra);
        assert!(configured.providers.entra_app);
        assert_eq!(configured.agents_per_user, 2);
        assert_eq!(configured.entra_app, Some(EntraAppSettings::default()));
        let mut policies = variables.clone();
        policies.extend([
            ("PUSH_ENTRA_REQUIRED_SCOPE", "bad user scope ignored"),
            ("PUSH_ENTRA_REQUIRED_ROLE", "bad user role ignored"),
            ("PUSH_ENTRA_ALLOWED_CLIENT_APPS", "bad user client ignored"),
            ("PUSH_ENTRA_MAX_SESSION_HOURS", "bad user hours ignored"),
            ("PUSH_ENTRA_APP_REQUIRED_ROLE", "Agent.Run"),
            (
                "PUSH_ENTRA_APP_ALLOWED_CLIENT_APPS",
                "22222222-0000-4000-8000-000000000002",
            ),
            ("PUSH_ENTRA_APP_MAX_SESSION_HOURS", "720"),
            ("PUSH_AGENTS_PER_USER", "0"),
        ]);
        let configured = config(&policies).unwrap();
        let app = configured.entra_app.unwrap();
        assert_eq!(app.required_role.as_deref(), Some("Agent.Run"));
        assert_eq!(app.client_apps.len(), 1);
        assert_eq!(app.max_session, std::time::Duration::from_secs(720 * 3600));
        assert_eq!(configured.agents_per_user, 0);
        assert_eq!(config(&REQUIRED).unwrap().entra_app, None);
        assert!(
            config(&with(
                "PUSH_ENTRA_APP_MAX_SESSION_HOURS",
                "invalid but disabled"
            ))
            .is_ok()
        );
        for tenants in ["common", "organizations", "consumers"] {
            let mut unrestricted = variables.clone();
            unrestricted.retain(|(key, _)| *key != "PUSH_ENTRA_ALLOWED_TENANTS");
            unrestricted.push(("PUSH_ENTRA_ALLOWED_TENANTS", tenants));
            assert!(config(&unrestricted).is_err());
        }
        for (key, bad) in [
            ("PUSH_ENTRA_APP_MAX_SESSION_HOURS", "0"),
            ("PUSH_ENTRA_APP_MAX_SESSION_HOURS", "721"),
            ("PUSH_ENTRA_APP_MAX_SESSION_HOURS", "1.5"),
            ("PUSH_ENTRA_APP_ALLOWED_CLIENT_APPS", "not-a-guid"),
            ("PUSH_ENTRA_APP_REQUIRED_ROLE", "two roles"),
            ("PUSH_AGENTS_PER_USER", "-1"),
            ("PUSH_AGENTS_PER_USER", "101"),
        ] {
            let mut invalid = variables.clone();
            invalid.push((key, bad));
            assert!(config(&invalid).is_err(), "{key}");
        }
    }

    #[test]
    fn the_validator_url_is_read_only_with_an_entra_provider() {
        let mut variables = REQUIRED.to_vec();
        variables.extend([
            ("PUSH_AUTH_PROVIDERS", "entra-app"),
            (
                "PUSH_ENTRA_CLIENT_ID",
                "11111111-0000-4000-8000-000000000001",
            ),
            (
                "PUSH_ENTRA_ALLOWED_TENANTS",
                "33333333-0000-4000-8000-000000000003",
            ),
            ("PUSH_ENTRA_VALIDATOR_URL", "http://127.0.0.1:9000/validate"),
            ("PUSH_ENTRA_VALIDATOR_TIMEOUT_MS", "500"),
        ]);
        let validator = config(&variables)
            .unwrap()
            .entra
            .unwrap()
            .validator
            .unwrap();
        assert_eq!(validator.url, "http://127.0.0.1:9000/validate");
        assert_eq!(validator.timeout, std::time::Duration::from_millis(500));
        let mut insecure = variables.clone();
        insecure.push(("PUSH_ENTRA_VALIDATOR_URL", "http://validator.example/"));
        assert!(matches!(
            config(&insecure),
            Err(ConfigError::Invalid {
                name: "PUSH_ENTRA_VALIDATOR_URL",
                ..
            })
        ));
        let mut password = with("PUSH_ENTRA_VALIDATOR_URL", "http://validator.example/");
        password.push(("PUSH_ENTRA_VALIDATOR_TIMEOUT_MS", "1"));
        assert!(config(&password).unwrap().entra.is_none());
    }

    #[test]
    fn agent_key_sign_in_is_explicit_and_bounded() {
        let mut variables = with("PUSH_AUTH_PROVIDERS", "password,agent-key");
        variables.push(("PUSH_AUTH_PUBLIC_URL", "https://api.example.com/"));
        let configured = config(&variables).unwrap();
        assert!(configured.providers.agent_key);
        assert_eq!(
            configured.agent_key,
            Some(AgentKeySettings {
                audience: "https://api.example.com".to_owned(),
                max_session: std::time::Duration::from_secs(24 * 3600),
            })
        );
        assert!(format!("{configured:?}").contains("agent_key"));
        let mut chosen = variables.clone();
        chosen.extend([
            (
                "PUSH_AUTH_AGENT_KEY_AUDIENCE",
                " https://api.example.com/agents ",
            ),
            ("PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS", "720"),
        ]);
        assert_eq!(
            config(&chosen).unwrap().agent_key,
            Some(AgentKeySettings {
                audience: "https://api.example.com/agents".to_owned(),
                max_session: std::time::Duration::from_secs(720 * 3600),
            })
        );
        let long: &'static str = Box::leak("a".repeat(257).into_boxed_str());
        for (name, bad) in [
            ("PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS", "0"),
            ("PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS", "721"),
            ("PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS", "1.5"),
            ("PUSH_AUTH_AGENT_KEY_AUDIENCE", "an audience"),
            ("PUSH_AUTH_AGENT_KEY_AUDIENCE", long),
        ] {
            let mut invalid = variables.clone();
            invalid.push((name, bad));
            assert!(
                matches!(config(&invalid), Err(ConfigError::Invalid { name: refused, .. }) if refused == name),
                "{name}={bad}"
            );
        }
        let mut disabled = REQUIRED.to_vec();
        disabled.extend([
            ("PUSH_AUTH_AGENT_KEY_AUDIENCE", "an audience"),
            ("PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS", "0"),
        ]);
        let configured = config(&disabled).unwrap();
        assert!(!configured.providers.agent_key);
        assert_eq!(configured.agent_key, None);
    }

    #[test]
    fn sign_in_is_email_and_password_unless_entra_is_chosen() {
        let default = config(&REQUIRED).unwrap();
        assert_eq!(
            default.providers,
            Providers {
                password: true,
                entra: false,
                entra_app: false,
                agent_key: false,
                external: false
            }
        );
        assert_eq!(default.entra, None);
        // The Entra variables are not read without the provider.
        assert!(config(&with("PUSH_ENTRA_ALLOWED_TENANTS", "common")).is_ok());
        let mut entra_only = REQUIRED.to_vec();
        entra_only.extend([
            ("PUSH_AUTH_PROVIDERS", "entra"),
            (
                "PUSH_ENTRA_ALLOWED_TENANTS",
                "33333333-0000-4000-8000-000000000003",
            ),
            (
                "PUSH_ENTRA_CLIENT_ID",
                "11111111-0000-4000-8000-000000000001",
            ),
        ]);
        let entra = config(&entra_only).unwrap();
        assert_eq!(
            entra.providers,
            Providers {
                password: false,
                entra: true,
                entra_app: false,
                agent_key: false,
                external: false
            }
        );
        assert_eq!(
            entra
                .entra
                .as_ref()
                .map(|settings| settings.tenants.clone()),
            Some(crate::entra::Tenants::Ids(vec![
                uuid::Uuid::parse_str("33333333-0000-4000-8000-000000000003").unwrap()
            ]))
        );
        entra_only.retain(|(name, _)| *name != "PUSH_ENTRA_CLIENT_ID");
        assert_eq!(
            config(&entra_only),
            Err(ConfigError::Missing("PUSH_ENTRA_CLIENT_ID"))
        );
        assert!(matches!(
            config(&with("PUSH_AUTH_PROVIDERS", "ldap")),
            Err(ConfigError::Invalid {
                name: "PUSH_AUTH_PROVIDERS",
                ..
            })
        ));
    }

    #[test]
    fn external_sign_in_reads_no_entra_variables() {
        let external = config(&with("PUSH_AUTH_PROVIDERS", "external")).unwrap();
        assert_eq!(
            external.providers,
            Providers {
                password: false,
                entra: false,
                entra_app: false,
                agent_key: false,
                external: true
            }
        );
        assert_eq!(external.entra, None);
    }

    #[test]
    fn the_admin_listener_needs_a_strong_token_and_is_off_without_one() {
        let default = config(&REQUIRED).unwrap();
        assert_eq!(default.admin_token, None);
        assert_eq!(default.admin_addr, "0.0.0.0:8082".parse().unwrap());
        let token = "admin-admin-admin-admin-admin-admin-1";
        let mut variables = with("PUSH_AUTH_ADMIN_TOKEN", token);
        variables.push(("PUSH_AUTH_ADMIN_ADDR", "127.0.0.1:9090"));
        let admin = config(&variables).unwrap();
        assert_eq!(admin.admin_token.as_deref(), Some(token));
        assert_eq!(admin.admin_addr, "127.0.0.1:9090".parse().unwrap());
        assert!(!format!("{admin:?}").contains(token));
        for weak in ["short", "an admin token with spaces in it, long enough"] {
            let message = config(&with("PUSH_AUTH_ADMIN_TOKEN", weak))
                .unwrap_err()
                .to_string();
            assert!(message.contains("PUSH_AUTH_ADMIN_TOKEN"), "{message}");
            assert!(!message.contains(weak), "{message}");
        }
    }

    const SIGNING_SECONDARY: &str = "CwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCws=";
    const LINK_SECONDARY: &str = "DQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0=";
    const ADMIN_PRIMARY: &str = "admin-primary-token-0123456789-abcdefgh";
    const ADMIN_SECONDARY: &str = "admin-secondary-token-0123456789-abcdefg";

    /// A complete overlap configuration with an admin API; `changes` replace or, with
    /// `None`, remove variables.
    fn overlap(changes: &[(&str, Option<&str>)]) -> Result<Config, ConfigError> {
        let mut variables: HashMap<String, String> = REQUIRED
            .iter()
            .chain(&[
                ("PUSH_SECRET_OVERLAP", "true"),
                ("PUSH_AUTH_ADMIN_TOKEN", ADMIN_PRIMARY),
                ("PUSH_AUTH_SIGNING_KEY_SECONDARY", SIGNING_SECONDARY),
                ("PUSH_AUTH_LINK_KEY_SECONDARY", LINK_SECONDARY),
                ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", ADMIN_SECONDARY),
            ])
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        for (name, value) in changes {
            match value {
                Some(value) => variables.insert(name.to_string(), value.to_string()),
                None => variables.remove(*name),
            };
        }
        Config::from_lookup(|name| variables.get(name).cloned())
    }

    #[test]
    fn overlap_reads_the_secondary_signing_link_and_admin_keys() {
        let configured = overlap(&[]).unwrap();
        assert_eq!(configured.signing_key, [7; 32]);
        assert_eq!(configured.signing_key_secondary, Some(vec![0x0b; 32]));
        assert_eq!(configured.link_key_secondary, Some(vec![0x0d; 32]));
        assert_eq!(
            configured.admin_token_secondary.as_deref(),
            Some(ADMIN_SECONDARY)
        );
        let single = config(&REQUIRED).unwrap();
        assert_eq!(single.signing_key_secondary, None);
        assert_eq!(single.link_key_secondary, None);
        assert_eq!(single.admin_token_secondary, None);
        // The admin API is optional, and so is its standby.
        let without_admin = overlap(&[
            ("PUSH_AUTH_ADMIN_TOKEN", None),
            ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", None),
        ])
        .unwrap();
        assert_eq!(without_admin.admin_token_secondary, None);
    }

    #[test]
    fn overlap_requires_distinct_secondary_signing_link_and_admin_keys() {
        for name in [
            "PUSH_AUTH_SIGNING_KEY_SECONDARY",
            "PUSH_AUTH_LINK_KEY_SECONDARY",
            "PUSH_AUTH_ADMIN_TOKEN_SECONDARY",
        ] {
            assert_eq!(
                overlap(&[(name, None)]).unwrap_err(),
                ConfigError::Missing(name)
            );
            assert_eq!(
                overlap(&[(name, Some(""))]).unwrap_err(),
                ConfigError::Missing(name)
            );
        }
        for (name, value) in [
            ("PUSH_AUTH_SIGNING_KEY_SECONDARY", "AAAA"),
            ("PUSH_AUTH_SIGNING_KEY_SECONDARY", "not base64!"),
            ("PUSH_AUTH_SIGNING_KEY_SECONDARY", SIGNING_KEY),
            ("PUSH_AUTH_LINK_KEY_SECONDARY", "AAAA"),
            ("PUSH_AUTH_LINK_KEY_SECONDARY", "not base64!"),
            ("PUSH_AUTH_LINK_KEY_SECONDARY", LINK_KEY),
            ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", "short"),
            (
                "PUSH_AUTH_ADMIN_TOKEN_SECONDARY",
                "a token with spaces in it, long enough",
            ),
            ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", ADMIN_PRIMARY),
        ] {
            let error = overlap(&[(name, Some(value))]).unwrap_err();
            let shown = format!("{error:?} {error}");
            assert!(shown.contains(name), "{name}={value}: {shown}");
            assert!(!shown.contains(value), "{name}={value}: {shown}");
        }
    }

    #[test]
    fn overlap_secondaries_can_come_from_files_and_fail_closed() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("auth-secondary-keys-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("secondary");
        let path_text = path.to_str().unwrap();
        for (name, value) in [
            ("PUSH_AUTH_SIGNING_KEY_SECONDARY", SIGNING_SECONDARY),
            ("PUSH_AUTH_LINK_KEY_SECONDARY", LINK_SECONDARY),
            ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", ADMIN_SECONDARY),
        ] {
            let file_name = format!("{name}_FILE");
            let from_file = [(name, None), (file_name.as_str(), Some(path_text))];
            std::fs::write(&path, format!("{value}\r\n")).unwrap();
            assert_eq!(
                overlap(&from_file).unwrap(),
                overlap(&[]).unwrap(),
                "{name}"
            );
            for content in ["", "\r\n", "sensitive-invalid-content"] {
                std::fs::write(&path, content).unwrap();
                let error = overlap(&from_file).unwrap_err();
                assert!(!format!("{error:?} {error}").contains("sensitive-invalid-content"));
            }
            std::fs::remove_file(&path).unwrap();
            assert!(overlap(&from_file).is_err(), "missing {name} file");
        }
        std::fs::remove_dir(&directory).unwrap();
    }

    #[test]
    fn secondaries_without_overlap_are_refused() {
        let mut stray = REQUIRED.to_vec();
        stray.push(("PUSH_AUTH_ADMIN_TOKEN", ADMIN_PRIMARY));
        for (name, value) in [
            ("PUSH_AUTH_SIGNING_KEY_SECONDARY", SIGNING_SECONDARY),
            ("PUSH_AUTH_LINK_KEY_SECONDARY", LINK_SECONDARY),
            ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", ADMIN_SECONDARY),
        ] {
            let mut variables = stray.clone();
            variables.push((name, value));
            let error = config(&variables).unwrap_err();
            let shown = format!("{error:?} {error}");
            assert!(shown.contains("PUSH_SECRET_OVERLAP"), "{shown}");
            assert!(!shown.contains(value), "{shown}");
            variables.push(("PUSH_SECRET_OVERLAP", "false"));
            assert!(config(&variables).is_err(), "{name} with overlap=false");
        }
        // A standby admin token without an admin token has no primary to stand by for.
        let error = overlap(&[("PUSH_AUTH_ADMIN_TOKEN", None)]).unwrap_err();
        assert!(format!("{error}").contains("PUSH_AUTH_ADMIN_TOKEN_SECONDARY"));
        assert!(config(&with("PUSH_SECRET_OVERLAP", "yes")).is_err());
    }

    #[test]
    fn secret_reload_is_off_by_default() {
        assert_eq!(config(&REQUIRED).unwrap().reload, None);
    }

    #[test]
    fn secret_reload_refuses_direct_values() {
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_SECRET_RELOAD", "true"));
        let error = config(&variables).unwrap_err();
        let shown = format!("{error:?} {error}");
        assert!(shown.contains("PUSH_AUTH_SIGNING_KEY"), "{shown}");
        assert!(shown.contains("_FILE"), "{shown}");
        assert!(!shown.contains(SIGNING_KEY), "{shown}");
        assert!(!shown.contains(LINK_KEY), "{shown}");
    }

    #[test]
    fn secret_reload_collects_the_secret_files() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("auth-reload-files-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let signing = directory.join("signing");
        let link = directory.join("link");
        std::fs::write(&signing, format!("{SIGNING_KEY}\n")).unwrap();
        std::fs::write(&link, LINK_KEY).unwrap();
        let mut variables = REQUIRED.to_vec();
        variables.retain(|(name, _)| !name.starts_with("PUSH_AUTH_SIGNING_KEY"));
        variables.retain(|(name, _)| !name.starts_with("PUSH_AUTH_LINK_KEY"));
        variables.extend([
            ("PUSH_SECRET_RELOAD", "true"),
            ("PUSH_SECRET_RELOAD_INTERVAL_SECONDS", "5"),
            ("PUSH_AUTH_SIGNING_KEY_FILE", signing.to_str().unwrap()),
            ("PUSH_AUTH_LINK_KEY_FILE", link.to_str().unwrap()),
        ]);
        let configured = config(&variables);
        std::fs::remove_dir_all(&directory).unwrap();
        let configured = configured.unwrap();
        assert_eq!(configured.signing_key, [7; 32]);
        assert_eq!(
            configured.reload,
            Some(push_credentials::ReloadSettings {
                interval: std::time::Duration::from_secs(5),
                files: [
                    ("PUSH_AUTH_LINK_KEY", link.clone()),
                    ("PUSH_AUTH_SIGNING_KEY", signing.clone()),
                ]
                .into_iter()
                .collect(),
            })
        );
        let shown = format!("{configured:?}");
        assert!(shown.contains("reload"), "{shown}");
        assert!(!shown.contains(SIGNING_KEY) && !shown.contains(LINK_KEY));
    }

    #[test]
    fn debug_output_hides_the_secondary_secrets() {
        let shown = format!("{:?}", overlap(&[]).unwrap());
        for secret in [
            SIGNING_SECONDARY,
            LINK_SECONDARY,
            ADMIN_SECONDARY,
            "[11, 11",
            "[13, 13",
        ] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains("admin_token_secondary"), "{shown}");
    }
}
