//! Configuration from environment variables.
//!
//! Internal API tokens also accept `_FILE` alternatives, read at startup; with
//! `PUSH_SECRET_RELOAD=true` their files are also read again while the service runs.

use std::net::SocketAddr;
use std::time::Duration;

use push_credentials::{AzureConfig, ConfigProblem, RedisTarget, Rejected, azure_for};
use push_store::{DatabaseTarget, DatabaseVars, StoreOptions, postgres_auth};

/// How the service runs. Read from the environment by [`Config::from_env`]:
///
/// | Variable | Meaning | Default |
/// |---|---|---|
/// | `PUSH_POSTGRES_AUTH` | `password` or `azure-entra` (Microsoft Entra ID tokens, spec 2026-10-18) | `password` |
/// | `PUSH_DATABASE_URL` | password mode: Postgres URL of the `push_messaging` database, as its owner | required |
/// | `PUSH_DATABASE_HOST`, `_PORT`, `_NAME`, `_USER`, `_CA_FILE` | Entra mode: the server, port (`5432`), database (`push_messaging`), the principal's role and an optional CA bundle | host and user required |
/// | `PUSH_REDIS_AUTH` | `password` or `azure-entra` | `password` |
/// | `PUSH_REDIS_URL` | password mode `redis://:password@host:6379`; Entra mode `rediss://host:port` | required |
/// | `PUSH_REDIS_USER`, `PUSH_REDIS_CA_FILE` | Entra mode: the ACL user (default: the token's `oid`) and an optional CA bundle | none |
/// | `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_FEDERATED_TOKEN_FILE`, `AZURE_AUTHORITY_HOST` | Entra mode: the identity (workload identity with the token file, else managed identity) | set by the AKS webhook |
/// | `PUSH_RUN_MIGRATIONS` | `true` or `false`: migrate at start-up (else `push-message-svc migrate` does) | `true` |
/// | `PUSH_GRPC_ADDR` | address of the `Messaging` gRPC API | `0.0.0.0:50051` |
/// | `PUSH_ACCOUNTS_GRPC_ADDR` | address of the `Accounts` gRPC API | `0.0.0.0:50052` |
/// | `PUSH_DIRECTORY_GRPC_ADDR` | address of the `Directory` gRPC API | `0.0.0.0:50053` |
/// | `PUSH_HEALTH_ADDR` | address of `/healthz` and `/readyz` | `0.0.0.0:8081` |
/// | `PUSH_DB_MAX_CONNECTIONS` | pool size, at least 1 | `10` |
/// | `PUSH_ACCOUNTS_TOKEN` | the worker's token for the `Accounts` API, 32 to 256 visible ASCII characters; without it `Accounts` refuses every call | none |
/// | `PUSH_DIRECTORY_TOKEN` | auth-svc's token for the `Directory` API, 32 to 256 visible ASCII characters and different from `PUSH_ACCOUNTS_TOKEN`; without it `Directory` refuses every call | none |
/// | `PUSH_MESSAGING_TOKEN` | the gateway's token for the `Messaging` API, 32 to 256 visible ASCII characters and different from the other two; without it `Messaging` refuses every call | none |
/// | `PUSH_SECRET_OVERLAP` | `true` or `false`: accept a second internal token per configured API during a secret rotation; read at start-up, so a restart applies a change | `false` |
/// | `PUSH_ACCOUNTS_TOKEN_SECONDARY`, `PUSH_DIRECTORY_TOKEN_SECONDARY`, `PUSH_MESSAGING_TOKEN_SECONDARY` | the second token of each API, with the same rules; required when overlap is on and that API's primary token is set, refused otherwise, and all six tokens must be different | none |
/// | `PUSH_SECRET_RELOAD` | `true` or `false`: read the internal tokens' `_FILE`s again while running, so a rotation needs no restart (a mounted Secret's atomic update); every configured token must then come from its `_FILE`. An API without a token at start-up stays off | `false` |
/// | `PUSH_SECRET_RELOAD_INTERVAL_SECONDS` | reload only: how often the files are read, 1 to 3600 | `30` |
/// | `PUSH_CALLS_ENABLED` | `1` or `0`: run the call engine (docs/calls.md); enable once every gateway and message-svc replica has calls | `0` |
/// | `PUSH_CALLS_RING_SECONDS` | how long a call rings, 10 to 120 | `45` |
/// | `PUSH_CALLS_DISCONNECT_GRACE_SECONDS` | how long a party device may be gone before its call fails, 5 to 120 | `30` |
/// | `PUSH_CALLS_HISTORY_DAYS` | how many days call history is kept, 1 to 3650; applies whether calls are enabled or not | `90` |
/// | `PUSH_AGENT_REFUSAL_MIN_S`, `PUSH_AGENT_REFUSAL_MAX_S` | a request an agent's policy refused stays pending a random time between these, in seconds (0 to 604800, min ≤ max), then ends like a decline | `600`, `21600` |
/// | `PUSH_AGENT_SWEEP_SECONDS` | how often due refusals are released, 1 to 300 | `30` |
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub database: DatabaseTarget,
    pub redis: RedisTarget,
    /// The identity, when a datastore uses Entra ID.
    pub azure: Option<AzureConfig>,
    pub run_migrations: bool,
    /// The Messaging gRPC API address.
    pub grpc_addr: SocketAddr,
    pub accounts_grpc_addr: SocketAddr,
    pub directory_grpc_addr: SocketAddr,
    pub health_addr: SocketAddr,
    pub store: StoreOptions,
    pub accounts_token: Option<String>,
    pub directory_token: Option<String>,
    pub messaging_token: Option<String>,
    /// Second internal tokens accepted during a secret rotation overlap.
    pub accounts_token_secondary: Option<String>,
    pub directory_token_secondary: Option<String>,
    pub messaging_token_secondary: Option<String>,
    pub calls: CallsConfig,
    pub agents: AgentsConfig,
    /// Runtime reload of the token files (`PUSH_SECRET_RELOAD`); none: read once.
    pub reload: Option<push_credentials::ReloadSettings>,
}

/// The tokens message-svc can reload from their files at run time.
const RELOADABLE: [&str; 6] = [
    "PUSH_ACCOUNTS_TOKEN",
    "PUSH_ACCOUNTS_TOKEN_SECONDARY",
    "PUSH_DIRECTORY_TOKEN",
    "PUSH_DIRECTORY_TOKEN_SECONDARY",
    "PUSH_MESSAGING_TOKEN",
    "PUSH_MESSAGING_TOKEN_SECONDARY",
];

/// Agent connections (spec 2026-11-06 agent connections §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentsConfig {
    /// The shortest time a refused request stays pending (`PUSH_AGENT_REFUSAL_MIN_S`).
    pub refusal_min: Duration,
    /// The longest (`PUSH_AGENT_REFUSAL_MAX_S`).
    pub refusal_max: Duration,
    /// How often due refusals are released (`PUSH_AGENT_SWEEP_SECONDS`).
    pub sweep: Duration,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self {
            refusal_min: Duration::from_secs(600),
            refusal_max: Duration::from_secs(21600),
            sweep: Duration::from_secs(30),
        }
    }
}

impl AgentsConfig {
    fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let refusal_min = seconds_in(lookup, "PUSH_AGENT_REFUSAL_MIN_S", 600, 0..=604_800)?;
        let refusal_max = seconds_in(lookup, "PUSH_AGENT_REFUSAL_MAX_S", 21600, 0..=604_800)?;
        if refusal_max < refusal_min {
            return Err(ConfigError::Invalid {
                name: "PUSH_AGENT_REFUSAL_MAX_S",
                value: refusal_max.as_secs().to_string(),
                reason: "must not be below PUSH_AGENT_REFUSAL_MIN_S".to_owned(),
            });
        }
        Ok(Self {
            refusal_min,
            refusal_max,
            sweep: seconds_in(lookup, "PUSH_AGENT_SWEEP_SECONDS", 30, 1..=300)?,
        })
    }
}

/// The call engine's settings (spec §12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallsConfig {
    /// Whether message-svc offers calls (`PUSH_CALLS_ENABLED`).
    pub enabled: bool,
    /// How long a call rings (`PUSH_CALLS_RING_SECONDS`).
    pub ring: Duration,
    /// How long a party device may be gone before its call fails
    /// (`PUSH_CALLS_DISCONNECT_GRACE_SECONDS`).
    pub grace: Duration,
    /// How many days call history is kept (`PUSH_CALLS_HISTORY_DAYS`).
    pub history_days: u32,
}

impl Default for CallsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ring: Duration::from_secs(45),
            grace: Duration::from_secs(30),
            history_days: 90,
        }
    }
}

impl CallsConfig {
    fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let enabled = match lookup("PUSH_CALLS_ENABLED").as_deref().map(str::trim) {
            None | Some("" | "0") => false,
            Some("1") => true,
            Some(other) => {
                return Err(ConfigError::Invalid {
                    name: "PUSH_CALLS_ENABLED",
                    value: other.to_owned(),
                    reason: "expected 1 or 0".to_owned(),
                });
            }
        };
        Ok(Self {
            enabled,
            ring: seconds_in(lookup, "PUSH_CALLS_RING_SECONDS", 45, 10..=120)?,
            grace: seconds_in(lookup, "PUSH_CALLS_DISCONNECT_GRACE_SECONDS", 30, 5..=120)?,
            history_days: history_days(lookup)?,
        })
    }
}

/// `PUSH_CALLS_HISTORY_DAYS`: 1 to 3650, 90 when unset or empty.
fn history_days(lookup: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    const NAME: &str = "PUSH_CALLS_HISTORY_DAYS";
    let days: u32 = parsed(lookup, NAME, 90)?;
    if (1..=3650).contains(&days) {
        Ok(days)
    } else {
        Err(ConfigError::Invalid {
            name: NAME,
            value: days.to_string(),
            reason: "expected an integer from 1 to 3650".to_owned(),
        })
    }
}

/// A whole number of seconds within `range`, or `default` when unset or empty.
fn seconds_in(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: u64,
    range: std::ops::RangeInclusive<u64>,
) -> Result<Duration, ConfigError> {
    let seconds: u64 = parsed(lookup, name, default)?;
    if range.contains(&seconds) {
        Ok(Duration::from_secs(seconds))
    } else {
        Err(ConfigError::Invalid {
            name,
            value: seconds.to_string(),
            reason: format!(
                "expected an integer from {} to {}",
                range.start(),
                range.end()
            ),
        })
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Config")
            .field("database", &self.database)
            .field("redis", &self.redis)
            .field("azure", &self.azure)
            .field("run_migrations", &self.run_migrations)
            .field("grpc_addr", &self.grpc_addr)
            .field("accounts_grpc_addr", &self.accounts_grpc_addr)
            .field("directory_grpc_addr", &self.directory_grpc_addr)
            .field("health_addr", &self.health_addr)
            .field("store", &self.store)
            .field(
                "accounts_token",
                &self.accounts_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "directory_token",
                &self.directory_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "messaging_token",
                &self.messaging_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "accounts_token_secondary",
                &self.accounts_token_secondary.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "directory_token_secondary",
                &self
                    .directory_token_secondary
                    .as_ref()
                    .map(|_| "<redacted>"),
            )
            .field(
                "messaging_token_secondary",
                &self
                    .messaging_token_secondary
                    .as_ref()
                    .map(|_| "<redacted>"),
            )
            .field("calls", &self.calls)
            .field("agents", &self.agents)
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
        let database = DatabaseTarget::from_lookup(
            lookup_dyn,
            mode,
            &DatabaseVars::own("push_messaging"),
            None,
        )
        .map_err(problem)?;
        let redis = RedisTarget::from_lookup(lookup_dyn).map_err(problem)?;
        let azure = azure_for(lookup_dyn, &[database.mode(), redis.mode()]).map_err(problem)?;
        let run_migrations = flag(&lookup, "PUSH_RUN_MIGRATIONS", true)?;
        let overlap = push_credentials::secret_overlap(&lookup).map_err(problem)?;
        let reload = push_credentials::secret_reload(lookup_dyn, &RELOADABLE).map_err(problem)?;
        let accounts_token = token(&lookup, "PUSH_ACCOUNTS_TOKEN")?;
        let directory_token = token(&lookup, "PUSH_DIRECTORY_TOKEN")?;
        if accounts_token.is_some() && accounts_token == directory_token {
            return Err(redacted(
                "PUSH_DIRECTORY_TOKEN",
                "must differ from PUSH_ACCOUNTS_TOKEN: each internal API has a token of its own"
                    .to_owned(),
            ));
        }
        let messaging_token = token(&lookup, "PUSH_MESSAGING_TOKEN")?;
        if messaging_token.is_some()
            && (messaging_token == accounts_token || messaging_token == directory_token)
        {
            return Err(redacted(
                "PUSH_MESSAGING_TOKEN",
                "must differ from PUSH_ACCOUNTS_TOKEN and PUSH_DIRECTORY_TOKEN: each internal \
                 API has a token of its own"
                    .to_owned(),
            ));
        }
        let secondaries = [
            secondary_token(
                &lookup,
                overlap,
                ("PUSH_ACCOUNTS_TOKEN", accounts_token.as_deref()),
                "PUSH_ACCOUNTS_TOKEN_SECONDARY",
            )?,
            secondary_token(
                &lookup,
                overlap,
                ("PUSH_DIRECTORY_TOKEN", directory_token.as_deref()),
                "PUSH_DIRECTORY_TOKEN_SECONDARY",
            )?,
            secondary_token(
                &lookup,
                overlap,
                ("PUSH_MESSAGING_TOKEN", messaging_token.as_deref()),
                "PUSH_MESSAGING_TOKEN_SECONDARY",
            )?,
        ];
        check_all_different(&[
            ("PUSH_ACCOUNTS_TOKEN", &accounts_token),
            ("PUSH_DIRECTORY_TOKEN", &directory_token),
            ("PUSH_MESSAGING_TOKEN", &messaging_token),
            ("PUSH_ACCOUNTS_TOKEN_SECONDARY", &secondaries[0]),
            ("PUSH_DIRECTORY_TOKEN_SECONDARY", &secondaries[1]),
            ("PUSH_MESSAGING_TOKEN_SECONDARY", &secondaries[2]),
        ])?;
        let [
            accounts_token_secondary,
            directory_token_secondary,
            messaging_token_secondary,
        ] = secondaries;
        Ok(Self {
            database,
            redis,
            azure,
            run_migrations,
            grpc_addr: parsed(&lookup, "PUSH_GRPC_ADDR", ([0, 0, 0, 0], 50051).into())?,
            accounts_grpc_addr: parsed(
                &lookup,
                "PUSH_ACCOUNTS_GRPC_ADDR",
                ([0, 0, 0, 0], 50052).into(),
            )?,
            directory_grpc_addr: parsed(
                &lookup,
                "PUSH_DIRECTORY_GRPC_ADDR",
                ([0, 0, 0, 0], 50053).into(),
            )?,
            health_addr: parsed(&lookup, "PUSH_HEALTH_ADDR", ([0, 0, 0, 0], 8081).into())?,
            store,
            accounts_token,
            directory_token,
            messaging_token,
            accounts_token_secondary,
            directory_token_secondary,
            messaging_token_secondary,
            calls: CallsConfig::from_lookup(&lookup)?,
            agents: AgentsConfig::from_lookup(&lookup)?,
            reload,
        })
    }
}

/// An internal token: unset or empty is `None`; otherwise it must pass [`check_token`].
fn token(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<Option<String>, ConfigError> {
    let token = push_credentials::application_secret(lookup, name).map_err(problem)?;
    if let Some(token) = &token {
        token_pair(token, None).map_err(|(_, reason)| redacted(name, reason))?;
    }
    Ok(token)
}

/// The second token of an internal API: required during an overlap when the API is on,
/// refused when it is not, and checked like the first.
fn secondary_token(
    lookup: &impl Fn(&str) -> Option<String>,
    overlap: bool,
    (primary, primary_value): (&'static str, Option<&str>),
    secondary: &'static str,
) -> Result<Option<String>, ConfigError> {
    let token = push_credentials::secondary_application_secret(
        lookup,
        primary,
        secondary,
        overlap,
        primary_value.is_some(),
    )
    .map_err(problem)?;
    if let (Some(primary_value), Some(token)) = (primary_value, &token) {
        token_pair(primary_value, Some(token))
            .map_err(|(_, reason)| redacted(secondary, reason))?;
    }
    Ok(token)
}

/// Every set token must differ from every other, so a token proves one API and one slot.
fn check_all_different(tokens: &[(&'static str, &Option<String>)]) -> Result<(), ConfigError> {
    for (index, (name, value)) in tokens.iter().enumerate() {
        let Some(value) = value else { continue };
        if let Some((other, _)) = tokens[..index]
            .iter()
            .find(|(_, other)| other.as_ref() == Some(value))
        {
            return Err(redacted(
                name,
                format!("must differ from {other}: every internal token is used for one API only"),
            ));
        }
    }
    Ok(())
}

/// A shared token fit for a header: 32 to 256 visible ASCII characters.
fn check_token(token: &str) -> Result<(), String> {
    if (32..=256).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic()) {
        Ok(())
    } else {
        Err("use 32 to 256 visible ASCII characters".to_owned())
    }
}

/// One internal API's token and its optional standby, by the rules of start-up and of a
/// reload: each passes [`check_token`] and the standby differs from the primary. Says
/// which value is refused, and why, never showing it. That every API's tokens differ
/// from the other APIs' is checked by `check_all_different` at start-up and against the
/// other APIs' current tokens on a reload.
pub(crate) fn token_pair(primary: &str, secondary: Option<&str>) -> Result<(), (Rejected, String)> {
    check_token(primary).map_err(|reason| (Rejected::Primary, reason))?;
    if let Some(secondary) = secondary {
        check_token(secondary).map_err(|reason| (Rejected::Secondary, reason))?;
        if secondary == primary {
            return Err((
                Rejected::Secondary,
                "must differ from the primary".to_owned(),
            ));
        }
    }
    Ok(())
}

/// What `push-message-svc migrate` reads: the database variables above, the identity,
/// and `PUSH_DATABASE_RUNTIME_ROLE`, a role granted the use of the `messaging` schema
/// when the migrating identity is not the one the service runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateConfig {
    pub database: DatabaseTarget,
    pub azure: Option<AzureConfig>,
    pub runtime_role: Option<String>,
}

impl MigrateConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let lookup_dyn: &dyn Fn(&str) -> Option<String> = &lookup;
        let mode = postgres_auth(lookup_dyn).map_err(problem)?;
        let database = DatabaseTarget::from_lookup(
            lookup_dyn,
            mode,
            &DatabaseVars::own("push_messaging"),
            None,
        )
        .map_err(problem)?;
        let azure = azure_for(lookup_dyn, &[database.mode()]).map_err(problem)?;
        let runtime_role = runtime_role(&lookup)?;
        Ok(Self {
            database,
            azure,
            runtime_role,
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

/// An invalid URL variable; the value is never shown because it carries a password.
fn redacted(name: &'static str, reason: String) -> ConfigError {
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

    #[test]
    fn mounted_internal_tokens_match_direct_configuration() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("message-mounted-keys-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("token");
        for name in [
            "PUSH_ACCOUNTS_TOKEN",
            "PUSH_DIRECTORY_TOKEN",
            "PUSH_MESSAGING_TOKEN",
        ] {
            let value = "internal-token-of-the-configuration-tests";
            std::fs::write(&path, format!("{value}\n")).unwrap();
            let mut direct = REQUIRED.to_vec();
            direct.push((name, value));
            let expected = config(&direct).unwrap();
            direct.pop();
            let file_name = format!("{name}_FILE");
            direct.push((&file_name, path.to_str().unwrap()));
            assert_eq!(config(&direct).unwrap(), expected, "{name}");
            direct.push((name, value));
            let error = config(&direct).unwrap_err();
            assert!(!format!("{error:?} {error}").contains(value));
        }
        std::fs::remove_dir_all(&directory).unwrap();
    }

    fn config(variables: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let variables: HashMap<String, String> = variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Config::from_lookup(|name| variables.get(name).cloned())
    }

    const REQUIRED: [(&str, &str); 2] = [
        (
            "PUSH_DATABASE_URL",
            "postgres://push:dbsecret@db/push_messaging",
        ),
        ("PUSH_REDIS_URL", "redis://:secret@redis:6379"),
    ];

    #[test]
    fn defaults_apply_when_only_the_urls_are_set() {
        let config = config(&REQUIRED).unwrap();
        assert_eq!(
            config.database,
            DatabaseTarget::Url(REQUIRED[0].1.to_owned())
        );
        assert_eq!(
            config.redis,
            RedisTarget::Password {
                url: REQUIRED[1].1.to_owned()
            }
        );
        assert_eq!(config.grpc_addr, "0.0.0.0:50051".parse().unwrap());
        assert_eq!(config.accounts_grpc_addr, "0.0.0.0:50052".parse().unwrap());
        assert_eq!(config.directory_grpc_addr, "0.0.0.0:50053".parse().unwrap());
        assert_eq!(config.health_addr, "0.0.0.0:8081".parse().unwrap());
        assert_eq!(config.store, StoreOptions::default());
        assert_eq!(config.accounts_token, None);
        assert_eq!(config.directory_token, None);
        assert_eq!(config.messaging_token, None);
    }

    #[test]
    fn entra_mode_reads_the_parts_and_the_identity() {
        let variables = [
            ("PUSH_POSTGRES_AUTH", "azure-entra"),
            ("PUSH_DATABASE_HOST", "pg.example.net"),
            ("PUSH_DATABASE_USER", "push-message-svc-id"),
            ("PUSH_REDIS_AUTH", "azure-entra"),
            ("PUSH_REDIS_URL", "rediss://cache.example.net:10000"),
            ("AZURE_CLIENT_ID", "client"),
            ("AZURE_TENANT_ID", "tenant"),
            (
                "AZURE_FEDERATED_TOKEN_FILE",
                "/var/run/secrets/azure/tokens/azure-identity-token",
            ),
            ("PUSH_RUN_MIGRATIONS", "false"),
        ];
        let entra = config(&variables).unwrap();
        assert!(
            matches!(entra.database, DatabaseTarget::Entra(ref database) if database.name == "push_messaging")
        );
        assert!(matches!(entra.redis, RedisTarget::Entra { .. }));
        assert!(entra.azure.is_some());
        assert!(!entra.run_migrations);
        let defaults = config(&REQUIRED).unwrap();
        assert!(defaults.run_migrations && defaults.azure.is_none());
    }

    #[test]
    fn calls_are_off_by_default_with_the_spec_durations() {
        let defaults = config(&REQUIRED).unwrap();
        assert_eq!(
            defaults.calls,
            CallsConfig {
                enabled: false,
                ring: Duration::from_secs(45),
                grace: Duration::from_secs(30),
                history_days: 90,
            }
        );
        let mut variables = REQUIRED.to_vec();
        variables.extend([
            ("PUSH_CALLS_ENABLED", "1"),
            ("PUSH_CALLS_RING_SECONDS", "10"),
            ("PUSH_CALLS_DISCONNECT_GRACE_SECONDS", "120"),
            ("PUSH_CALLS_HISTORY_DAYS", "3650"),
        ]);
        let calls = config(&variables).unwrap().calls;
        assert!(calls.enabled);
        assert_eq!(calls.ring, Duration::from_secs(10));
        assert_eq!(calls.grace, Duration::from_secs(120));
        assert_eq!(calls.history_days, 3650);
        for off in ["0", ""] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_CALLS_ENABLED", off));
            assert!(!config(&variables).unwrap().calls.enabled, "{off:?}");
        }
    }

    #[test]
    fn calls_settings_out_of_range_name_their_variable() {
        let cases = [
            ("PUSH_CALLS_ENABLED", "true"),
            ("PUSH_CALLS_ENABLED", "yes"),
            ("PUSH_CALLS_RING_SECONDS", "9"),
            ("PUSH_CALLS_RING_SECONDS", "121"),
            ("PUSH_CALLS_RING_SECONDS", "forty"),
            ("PUSH_CALLS_DISCONNECT_GRACE_SECONDS", "4"),
            ("PUSH_CALLS_DISCONNECT_GRACE_SECONDS", "121"),
            ("PUSH_CALLS_DISCONNECT_GRACE_SECONDS", "-1"),
            ("PUSH_CALLS_HISTORY_DAYS", "0"),
            ("PUSH_CALLS_HISTORY_DAYS", "3651"),
            ("PUSH_CALLS_HISTORY_DAYS", "ninety"),
        ];
        for (name, value) in cases {
            let mut variables = REQUIRED.to_vec();
            variables.push((name, value));
            let error = config(&variables).unwrap_err();
            assert!(
                matches!(&error, ConfigError::Invalid { name: named, .. } if *named == name),
                "{name}={value}: {error}"
            );
            assert!(error.to_string().contains(name), "{error}");
        }
    }

    #[test]
    fn run_migrations_is_a_boolean() {
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_RUN_MIGRATIONS", "maybe"));
        assert!(matches!(
            config(&variables),
            Err(ConfigError::Invalid {
                name: "PUSH_RUN_MIGRATIONS",
                ..
            })
        ));
    }

    #[test]
    fn the_internal_tokens_are_checked_and_never_shown() {
        let (accounts, directory) = ("t0ken-".repeat(6), "d1rectory-".repeat(4));
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_ACCOUNTS_TOKEN", &accounts));
        variables.push(("PUSH_DIRECTORY_TOKEN", &directory));
        let configured = config(&variables).unwrap();
        assert_eq!(
            configured.accounts_token.as_deref(),
            Some(accounts.as_str())
        );
        assert_eq!(
            configured.directory_token.as_deref(),
            Some(directory.as_str())
        );
        let shown = format!("{configured:?}");
        assert!(!shown.contains(&accounts) && !shown.contains(&directory));
        for name in ["PUSH_ACCOUNTS_TOKEN", "PUSH_DIRECTORY_TOKEN"] {
            for bad in ["too-short", "with a space but long enough to pass 32"] {
                let mut variables = REQUIRED.to_vec();
                variables.push((name, bad));
                let message = config(&variables).unwrap_err().to_string();
                assert!(message.contains(name), "{message}");
                assert!(!message.contains(bad), "{message}");
            }
        }
    }

    #[test]
    fn the_two_internal_tokens_must_differ() {
        let shared = "s4me-".repeat(8);
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_ACCOUNTS_TOKEN", &shared));
        variables.push(("PUSH_DIRECTORY_TOKEN", &shared));
        let message = config(&variables).unwrap_err().to_string();
        assert!(message.contains("PUSH_ACCOUNTS_TOKEN"), "{message}");
        assert!(message.contains("PUSH_DIRECTORY_TOKEN"), "{message}");
        assert!(!message.contains(&shared), "{message}");
    }

    #[test]
    fn the_gateways_messaging_token_is_checked_and_differs_from_the_others() {
        let (accounts, directory, messaging) = (
            "t0ken-".repeat(6),
            "d1rectory-".repeat(4),
            "m3ssaging-".repeat(4),
        );
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_ACCOUNTS_TOKEN", &accounts));
        variables.push(("PUSH_DIRECTORY_TOKEN", &directory));
        variables.push(("PUSH_MESSAGING_TOKEN", &messaging));
        let configured = config(&variables).unwrap();
        assert_eq!(
            configured.messaging_token.as_deref(),
            Some(messaging.as_str())
        );
        assert!(!format!("{configured:?}").contains(&messaging));
        for shared in [&accounts, &directory] {
            let mut variables = REQUIRED.to_vec();
            variables.push(("PUSH_ACCOUNTS_TOKEN", &accounts));
            variables.push(("PUSH_DIRECTORY_TOKEN", &directory));
            variables.push(("PUSH_MESSAGING_TOKEN", shared));
            let message = config(&variables).unwrap_err().to_string();
            assert!(message.contains("PUSH_MESSAGING_TOKEN"), "{message}");
            assert!(!message.contains(shared.as_str()), "{message}");
        }
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_MESSAGING_TOKEN", "too-short"));
        assert!(config(&variables).is_err());
    }

    const INTERNAL: [(&str, &str); 6] = [
        (
            "PUSH_ACCOUNTS_TOKEN",
            "accounts-primary-0123456789abcdef-0123",
        ),
        (
            "PUSH_DIRECTORY_TOKEN",
            "directory-primary-0123456789abcdef-012",
        ),
        (
            "PUSH_MESSAGING_TOKEN",
            "messaging-primary-0123456789abcdef-012",
        ),
        (
            "PUSH_ACCOUNTS_TOKEN_SECONDARY",
            "accounts-standby-0123456789abcdef-0123",
        ),
        (
            "PUSH_DIRECTORY_TOKEN_SECONDARY",
            "directory-standby-0123456789abcdef-012",
        ),
        (
            "PUSH_MESSAGING_TOKEN_SECONDARY",
            "messaging-standby-0123456789abcdef-012",
        ),
    ];

    fn overlap(changes: &[(&str, Option<&str>)]) -> Result<Config, ConfigError> {
        let mut variables: HashMap<String, String> = REQUIRED
            .iter()
            .chain(&INTERNAL)
            .chain(&[("PUSH_SECRET_OVERLAP", "true")])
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
    fn overlap_reads_the_secondary_of_every_configured_api() {
        let configured = overlap(&[]).unwrap();
        assert_eq!(
            configured.accounts_token_secondary.as_deref(),
            Some(INTERNAL[3].1)
        );
        assert_eq!(
            configured.directory_token_secondary.as_deref(),
            Some(INTERNAL[4].1)
        );
        assert_eq!(
            configured.messaging_token_secondary.as_deref(),
            Some(INTERNAL[5].1)
        );
        let shown = format!("{configured:?}");
        assert!(INTERNAL.iter().all(|(_, value)| !shown.contains(value)));
        let single = config(&REQUIRED).unwrap();
        assert_eq!(single.accounts_token_secondary, None);
        assert_eq!(single.directory_token_secondary, None);
        assert_eq!(single.messaging_token_secondary, None);
    }

    #[test]
    fn overlap_requires_secondaries_for_configured_apis() {
        for (primary, secondary) in [(0, 3), (1, 4), (2, 5)] {
            let (secondary_name, primary_name) = (INTERNAL[secondary].0, INTERNAL[primary].0);
            for missing in [None, Some("")] {
                assert_eq!(
                    overlap(&[(secondary_name, missing)]).unwrap_err(),
                    ConfigError::Missing(secondary_name)
                );
            }
            let error = overlap(&[(secondary_name, Some("too-short"))]).unwrap_err();
            assert!(error.to_string().contains(secondary_name), "{error}");
            assert!(!error.to_string().contains("too-short"), "{error}");
            // A secondary whose API is off would otherwise be silently ignored.
            let orphan = overlap(&[(primary_name, None)]).unwrap_err();
            assert!(orphan.to_string().contains(secondary_name), "{orphan}");
            assert!(overlap(&[(primary_name, None), (secondary_name, None)]).is_ok());
        }
    }

    #[test]
    fn secondaries_without_overlap_are_refused() {
        for overlap_setting in [Some("false"), None] {
            let error = overlap(&[("PUSH_SECRET_OVERLAP", overlap_setting)]).unwrap_err();
            assert!(error.to_string().contains("_SECONDARY"), "{error}");
            assert!(error.to_string().contains("PUSH_SECRET_OVERLAP"), "{error}");
            for (_, value) in &INTERNAL[3..] {
                assert!(!error.to_string().contains(value), "{error}");
            }
        }
        let primaries_only = [
            ("PUSH_SECRET_OVERLAP", None),
            (INTERNAL[3].0, None),
            (INTERNAL[4].0, None),
            (INTERNAL[5].0, None),
        ];
        assert!(overlap(&primaries_only).is_ok());
    }

    #[test]
    fn all_six_internal_tokens_must_differ() {
        for (index, (name, _)) in INTERNAL.iter().enumerate().skip(3) {
            for (other_index, (_, other_value)) in INTERNAL.iter().enumerate() {
                if other_index == index {
                    continue;
                }
                let error = overlap(&[(name, Some(other_value))]).unwrap_err();
                assert!(error.to_string().contains(name), "{error}");
                assert!(!error.to_string().contains(other_value), "{error}");
            }
        }
    }

    #[test]
    fn secret_reload_is_off_by_default() {
        assert_eq!(config(&REQUIRED).unwrap().reload, None);
        assert_eq!(overlap(&[]).unwrap().reload, None);
    }

    #[test]
    fn secret_reload_refuses_direct_token_values() {
        for (name, value) in INTERNAL {
            let error = overlap(&[
                ("PUSH_SECRET_RELOAD", Some("true")),
                // Only `name` is given directly; the others are unset.
                (INTERNAL[0].0, None),
                (INTERNAL[1].0, None),
                (INTERNAL[2].0, None),
                (INTERNAL[3].0, None),
                (INTERNAL[4].0, None),
                (INTERNAL[5].0, None),
                ("PUSH_SECRET_OVERLAP", None),
                (name, Some(value)),
            ])
            .unwrap_err();
            let shown = format!("{error:?} {error}");
            assert!(shown.contains(name), "{shown}");
            assert!(shown.contains("_FILE"), "{shown}");
            assert!(!shown.contains(value), "{shown}");
        }
    }

    #[test]
    fn secret_reload_collects_the_token_files() {
        let directory = std::path::PathBuf::from("target")
            .join(format!("message-reload-files-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let mut variables: Vec<(String, String)> = REQUIRED
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let mut files = std::collections::BTreeMap::new();
        for (name, value) in INTERNAL {
            let path = directory.join(name);
            std::fs::write(&path, format!("{value}\n")).unwrap();
            variables.push((format!("{name}_FILE"), path.to_str().unwrap().to_owned()));
            files.insert(name, path);
        }
        variables.extend([
            ("PUSH_SECRET_OVERLAP".to_owned(), "true".to_owned()),
            ("PUSH_SECRET_RELOAD".to_owned(), "true".to_owned()),
            (
                "PUSH_SECRET_RELOAD_INTERVAL_SECONDS".to_owned(),
                "7".to_owned(),
            ),
        ]);
        let variables: HashMap<String, String> = variables.into_iter().collect();
        let configured = Config::from_lookup(|name| variables.get(name).cloned());
        std::fs::remove_dir_all(&directory).unwrap();
        let configured = configured.unwrap();
        assert_eq!(configured.accounts_token.as_deref(), Some(INTERNAL[0].1));
        assert_eq!(
            configured.messaging_token_secondary.as_deref(),
            Some(INTERNAL[5].1)
        );
        assert_eq!(
            configured.reload,
            Some(push_credentials::ReloadSettings {
                interval: Duration::from_secs(7),
                files,
            })
        );
        let shown = format!("{configured:?}");
        assert!(shown.contains("reload"), "{shown}");
        assert!(INTERNAL.iter().all(|(_, value)| !shown.contains(value)));
    }

    #[test]
    fn a_token_pair_follows_the_start_up_rules() {
        let (primary, secondary) = (INTERNAL[0].1, INTERNAL[3].1);
        assert!(token_pair(primary, None).is_ok());
        assert!(token_pair(primary, Some(secondary)).is_ok());
        assert_eq!(
            token_pair("too-short", Some(secondary)).unwrap_err().0,
            push_credentials::Rejected::Primary
        );
        for bad in [
            "too-short",
            "with a space but long enough to pass 32",
            primary,
        ] {
            let (rejected, reason) = token_pair(primary, Some(bad)).unwrap_err();
            assert_eq!(rejected, push_credentials::Rejected::Secondary);
            assert!(!reason.contains(bad), "{reason}");
        }
    }

    #[test]
    fn the_urls_are_required() {
        assert_eq!(
            config(&REQUIRED[1..]),
            Err(ConfigError::Missing("PUSH_DATABASE_URL"))
        );
        assert_eq!(
            config(&[REQUIRED[0], ("PUSH_REDIS_URL", "")]),
            Err(ConfigError::Missing("PUSH_REDIS_URL"))
        );
    }

    #[test]
    fn addresses_and_pool_size_can_be_set() {
        let mut variables = REQUIRED.to_vec();
        variables.extend([
            ("PUSH_GRPC_ADDR", "127.0.0.1:6000"),
            ("PUSH_ACCOUNTS_GRPC_ADDR", "127.0.0.1:6002"),
            ("PUSH_DIRECTORY_GRPC_ADDR", "127.0.0.1:6003"),
            ("PUSH_HEALTH_ADDR", "127.0.0.1:6001"),
            ("PUSH_DB_MAX_CONNECTIONS", "3"),
        ]);
        let config = config(&variables).unwrap();
        assert_eq!(config.grpc_addr, "127.0.0.1:6000".parse().unwrap());
        assert_eq!(config.accounts_grpc_addr, "127.0.0.1:6002".parse().unwrap());
        assert_eq!(
            config.directory_grpc_addr,
            "127.0.0.1:6003".parse().unwrap()
        );
        assert_eq!(config.health_addr, "127.0.0.1:6001".parse().unwrap());
        assert_eq!(config.store.max_connections, 3);
    }

    #[test]
    fn unusable_values_fail_start_up_without_echoing_the_urls() {
        let bad = |name: &str, value: &str| {
            let mut variables = REQUIRED.to_vec();
            variables.retain(|(key, _)| *key != name);
            variables.push((name, value));
            config(&variables).unwrap_err().to_string()
        };
        let message = bad("PUSH_DATABASE_URL", "postgres://push:hunter2@db:notaport/x");
        assert!(message.contains("PUSH_DATABASE_URL"), "{message}");
        assert!(!message.contains("hunter2"), "{message}");
        let message = bad("PUSH_DATABASE_URL", "mysql://push:hunter2@db/x");
        assert!(message.contains("PUSH_DATABASE_URL"), "{message}");
        assert!(!message.contains("hunter2"), "{message}");
        let message = bad("PUSH_REDIS_URL", "http://:hunter2@redis:6379");
        assert!(message.contains("PUSH_REDIS_URL"), "{message}");
        assert!(!message.contains("hunter2"), "{message}");
        let message = bad("PUSH_DB_MAX_CONNECTIONS", "0");
        assert!(message.contains("PUSH_DB_MAX_CONNECTIONS"), "{message}");
    }

    #[test]
    fn debug_output_hides_the_urls() {
        let config = config(&REQUIRED).unwrap();
        let shown = format!("{config:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }

    #[test]
    fn malformed_additional_api_addresses_are_not_ignored() {
        for name in ["PUSH_ACCOUNTS_GRPC_ADDR", "PUSH_DIRECTORY_GRPC_ADDR"] {
            let mut variables = REQUIRED.to_vec();
            variables.push((name, "not-an-address"));
            assert!(matches!(
                config(&variables),
                Err(ConfigError::Invalid { name: bad, .. }) if bad == name
            ));
        }
    }

    #[test]
    fn a_malformed_address_is_refused() {
        let mut variables = REQUIRED.to_vec();
        variables.push(("PUSH_GRPC_ADDR", "not-an-address"));
        assert!(matches!(
            config(&variables),
            Err(ConfigError::Invalid {
                name: "PUSH_GRPC_ADDR",
                ..
            })
        ));
    }
}
