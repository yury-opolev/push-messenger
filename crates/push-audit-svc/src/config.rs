//! The settings of push-audit, read from the environment at start.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `PUSH_AUDIT_CONFIG_FILE` | The `audit:` settings as JSON. Without it, audit is off. |
//! | `PUSH_AUDIT_PREVIEW` | `1` acknowledges that audit is a preview. |
//! | `PUSH_MESSAGING_DATABASE_URL` | message-svc's database, as the drain role. |
//! | `PUSH_AUDIT_ARCHIVE_URL` | The locked archive: finalized days and manifests. |
//! | `PUSH_AUDIT_STAGING_URL` | The unlocked staging area of the open day. |
//! | `PUSH_AUDIT_KEY_PROVIDER` | `local`, or a cloud key provider of attachments. |
//! | `PUSH_AUDIT_UNLOCKED_ARCHIVE` | `1` runs with an archive of local files, unverified, for development. |
//! | `PUSH_AUDIT_S3_*` | The endpoint, region and credential files of S3 stores ([`S3Options`]). |
//! | `PUSH_AUDIT_HOT_*` | The hot store's database and roles ([`HotConfig`]). |
//! | `PUSH_AUDIT_METRICS_ADDR` | The metrics listener's address. Without it, none is bound. |
//! | `PUSH_AUDIT_ADMIN_*` | The admin listener, its token and Entra sign-in ([`AdminConfig`]). |
//!
//! In Entra mode the database is named by `PUSH_MESSAGING_DATABASE_HOST`, `_PORT`, `_NAME`,
//! `_USER` and `_CA_FILE` instead of the URL.

use push_audit::{AuditConfig, ConfigError};
use push_credentials::{AzureConfig, ConfigProblem, azure_for};
use push_store::{DatabaseTarget, DatabaseVars, postgres_auth};

use crate::keys::TrailKey;
use crate::lock_probe::Backend;
use crate::sink::S3Options;

mod admin;
mod hot;
mod hot_tables;
mod metrics;

pub use admin::AdminConfig;
pub use hot::{HOT_DATABASE, HotConfig, HotTarget};
pub use hot_tables::TablesTarget;
pub const PREVIEW_VARIABLE: &str = "PUSH_AUDIT_PREVIEW";
pub const ARCHIVE_URL: &str = "PUSH_AUDIT_ARCHIVE_URL";
pub const STAGING_URL: &str = "PUSH_AUDIT_STAGING_URL";
pub const UNLOCKED_ARCHIVE: &str = "PUSH_AUDIT_UNLOCKED_ARCHIVE";

/// message-svc's database, which push-audit reaches as the drain role.
pub const MESSAGING_DATABASE: DatabaseVars = DatabaseVars {
    url: "PUSH_MESSAGING_DATABASE_URL",
    host: "PUSH_MESSAGING_DATABASE_HOST",
    port: "PUSH_MESSAGING_DATABASE_PORT",
    name: "PUSH_MESSAGING_DATABASE_NAME",
    user: "PUSH_MESSAGING_DATABASE_USER",
    ca_file: "PUSH_MESSAGING_DATABASE_CA_FILE",
    default_name: "push_messaging",
};

/// Why push-audit refuses to start. No message repeats a value.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error("the audit configuration cannot be read; check its syntax, keys and values")]
    Unreadable,
    #[error(transparent)]
    Refused(ConfigError),
    #[error("audit is a preview: set {PREVIEW_VARIABLE}=1 to run push-audit, in staging only")]
    Preview,
    #[error("{0} must be set")]
    Missing(&'static str),
    #[error("{name} is not valid: {reason}")]
    Invalid { name: &'static str, reason: String },
    #[error("the trail key must be its own key, not the attachment key")]
    SharedKey,
    #[error("the trail key cannot be loaded")]
    Key,
}

/// What push-audit does.
#[derive(Debug)]
pub enum Startup {
    /// Audit is off and no primary sink is kept: there is nothing to drain or finalize.
    Off,
    Run(Box<ServiceConfig>),
}

/// The settings of a running push-audit. `Debug` shows no URLs or key details.
pub struct ServiceConfig {
    pub audit: AuditConfig,
    pub database: DatabaseTarget,
    /// The hot store of recent records.
    pub hot: HotConfig,
    pub azure: Option<AzureConfig>,
    pub archive_url: String,
    pub staging_url: String,
    /// How S3 stores are reached.
    pub s3: S3Options,
    pub key: TrailKey,
    /// Whether the archive must prove its lock at start ([`crate::lock_probe`]).
    pub probe_lock: bool,
    /// The admin listener, or `None` when no token and no Entra is set.
    pub admin: Option<AdminConfig>,
    /// The metrics listener's address, or None when none is bound.
    pub metrics: Option<std::net::SocketAddr>,
}

impl std::fmt::Debug for ServiceConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServiceConfig")
            .field("enabled", &self.audit.enabled)
            .field("database", &self.database)
            .field("key", &self.key)
            .field("probe_lock", &self.probe_lock)
            .finish_non_exhaustive()
    }
}

/// Reads the settings. With audit off and no primary sink, nothing else is read.
pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Startup, StartupError> {
    let audit = AuditConfig::from_lookup(lookup).map_err(refused)?;
    let warnings = audit.validate().map_err(refused)?;
    if !audit.enabled && audit.sink.primary.is_none() {
        return Ok(Startup::Off);
    }
    if lookup(PREVIEW_VARIABLE).as_deref() != Some("1") {
        return Err(StartupError::Preview);
    }
    tracing::info!(enabled = audit.enabled, "{}", audit.redacted());
    for warning in warnings {
        tracing::warn!("{warning}");
    }
    let mode = postgres_auth(lookup).map_err(problem)?;
    let database =
        DatabaseTarget::from_lookup(lookup, mode, &MESSAGING_DATABASE, None).map_err(problem)?;
    let hot = HotConfig::from_lookup(lookup, &audit, mode, &database)?;
    let azure = azure_for(lookup, &[database.mode(), hot.mode()]).map_err(problem)?;
    let (archive_url, staging_url) = locations(lookup)?;
    check_hold(&audit, &archive_url)?;
    Ok(Startup::Run(Box::new(ServiceConfig {
        audit,
        database,
        hot,
        azure,
        archive_url,
        staging_url,
        s3: S3Options::from_lookup(lookup)?,
        key: TrailKey::from_lookup(lookup)?,
        probe_lock: probe_lock(lookup)?,
        admin: AdminConfig::from_lookup(lookup)?,
        metrics: metrics::address(lookup)?,
    })))
}

/// Whether the lock probe runs. `PUSH_AUDIT_UNLOCKED_ARCHIVE=1` lets an archive of local
/// files run without it, for development only: nothing then proves that the archive refuses
/// changes. An S3 archive is always verified.
fn probe_lock(lookup: &dyn Fn(&str) -> Option<String>) -> Result<bool, StartupError> {
    match lookup(UNLOCKED_ARCHIVE).as_deref().map(str::trim) {
        None | Some("") => Ok(true),
        Some("1") => Ok(false),
        Some(_) => Err(StartupError::Invalid {
            name: UNLOCKED_ARCHIVE,
            reason: "must be 1 or unset".into(),
        }),
    }
}

/// The archive and staging URLs. They must differ: staging is deleted, the archive is locked.
fn locations(lookup: &dyn Fn(&str) -> Option<String>) -> Result<(String, String), StartupError> {
    let required = |name: &'static str| {
        lookup(name)
            .filter(|value| !value.trim().is_empty())
            .ok_or(StartupError::Missing(name))
    };
    let archive = required(ARCHIVE_URL)?;
    let staging = required(STAGING_URL)?;
    if archive.trim_end_matches('/') == staging.trim_end_matches('/') {
        return Err(StartupError::Invalid {
            name: STAGING_URL,
            reason: format!(
                "must differ from {ARCHIVE_URL}: staging is deleted, the archive is locked"
            ),
        });
    }
    Ok((archive, staging))
}

/// A legal hold is an Azure feature: it is refused for any other archive.
fn check_hold(audit: &AuditConfig, archive_url: &str) -> Result<(), StartupError> {
    let azure = Backend::of(archive_url) == Some(Backend::Azure);
    if audit.retention.legal_hold && !azure {
        return Err(StartupError::Invalid {
            name: ARCHIVE_URL,
            reason:
                "audit.retention.legalHold needs an Azure archive; other stores have no legal hold"
                    .into(),
        });
    }
    Ok(())
}

fn refused(error: ConfigError) -> StartupError {
    match error {
        ConfigError::Parse(_) => StartupError::Unreadable,
        other => StartupError::Refused(other),
    }
}

pub(crate) fn problem(problem: ConfigProblem) -> StartupError {
    match problem {
        ConfigProblem::Missing(name) => StartupError::Missing(name),
        ConfigProblem::Invalid { name, reason } => StartupError::Invalid { name, reason },
    }
}

#[cfg(test)]
mod tests;
