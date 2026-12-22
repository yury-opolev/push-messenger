//! The `audit:` settings of a deployment, with the defaults of the chart.

use serde::{Deserialize, Serialize};

use crate::choices::{
    ArchiveFormat, AttachmentMode, BlobProvider, Content, Erasure, EventFamily, ExportSinkType,
    HotBackend, OptOutRule, PostgresAuth, Scope, SinkFailure, SinkType, TablesAuth, TablesProvider,
};

/// The environment variable that names the mounted JSON file with the `audit:` settings.
pub const CONFIG_FILE_VARIABLE: &str = "PUSH_AUDIT_CONFIG_FILE";

/// Why the audit configuration cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("the audit configuration cannot be read: {0}")]
    Parse(String),
    #[error("{CONFIG_FILE_VARIABLE} must name a readable audit configuration file: {0}")]
    Read(String),
    #[error("the audit configuration is refused: {}", .0.join("; "))]
    Invalid(Vec<String>),
}

/// The whole `audit:` tree. Audit is off by default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct AuditConfig {
    pub enabled: bool,
    pub scope: Scope,
    pub content: Content,
    pub include: Vec<EventFamily>,
    pub attachments: AttachmentMode,
    pub opt_out: OptOut,
    pub retention: Retention,
    pub erasure: Erasure,
    pub sink: Sink,
    pub hot: Hot,
    pub quota: Quota,
    pub tiering: Tiering,
    pub on_sink_failure: SinkFailure,
    pub buffer: Buffer,
    pub exports: Exports,
    /// Records the current chat state once when audit is turned on.
    pub backfill: bool,
}

/// Whether people and agents may opt out. The member, or the agent's owner, decides.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct OptOut {
    pub people: OptOutRule,
    pub agents: OptOutRule,
}

/// How long records are kept, in days.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Retention {
    pub days: Option<i64>,
    /// Applies to the records of deleted accounts.
    pub deleted_account_days: Option<i64>,
    /// Suspends expiry until it is turned off.
    pub legal_hold: bool,
}

/// Where records are written.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Sink {
    pub primary: Option<PrimarySink>,
    pub format: ArchiveFormat,
    pub export: Vec<ExportSink>,
}

/// The immutable archive, the system of record. Its debug output hides the key reference.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct PrimarySink {
    #[serde(rename = "type")]
    pub kind: SinkType,
    pub provider: Option<BlobProvider>,
    pub container: Option<String>,
    /// The reference to the trail's own encryption key.
    pub key_ref: Option<String>,
}

/// A copy of the records for another system. Its failures never block the primary sink.
///
/// Its debug output keeps only the scheme, host and port of the endpoint.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportSink {
    #[serde(rename = "type")]
    pub kind: ExportSinkType,
    #[serde(default)]
    pub endpoint: Option<String>,
    /// The name of a key in the consumer Secret that holds the sink's credential, never the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<String>,
}

/// The hot store: a cache of the archive for fast export of recent records.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Hot {
    pub backend: HotBackend,
    pub postgres: HotPostgres,
    pub tables: HotTables,
    pub days: i64,
    pub max_gb: Option<i64>,
    pub rehydrate_max_gb: i64,
    pub rehydrate_ttl_days: i64,
}

/// The PostgreSQL hot store. Without a host it uses the chart's database settings.
///
/// Its debug output hides a host that is not a bare host name with an optional port.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct HotPostgres {
    pub host: Option<String>,
    pub database: String,
    pub auth: PostgresAuth,
}

/// The table service hot store.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct HotTables {
    pub provider: TablesProvider,
    pub account: Option<String>,
    pub auth: TablesAuth,
}

/// The size limit of the archive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Quota {
    pub max_gb: i64,
}

/// The ages, in days, at which archive objects move to cheaper storage tiers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Tiering {
    pub cool_after_days: Option<i64>,
    pub cold_after_days: Option<i64>,
    pub archive_after_days: Option<i64>,
}

/// The bound of the outbox while the sink is down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Buffer {
    pub max_records: i64,
}

/// Where admin exports may go, and how they are labelled.
///
/// Its debug output drops the user name, query and fragment of URL targets.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Exports {
    pub allowed_targets: Vec<String>,
    pub expiry_days: i64,
    /// The classification written into each package manifest.
    pub label: String,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            scope: Scope::default(),
            content: Content::default(),
            include: EventFamily::ALL.to_vec(),
            attachments: AttachmentMode::default(),
            opt_out: OptOut::default(),
            retention: Retention::default(),
            erasure: Erasure::default(),
            sink: Sink::default(),
            hot: Hot::default(),
            quota: Quota::default(),
            tiering: Tiering::default(),
            on_sink_failure: SinkFailure::default(),
            buffer: Buffer::default(),
            exports: Exports::default(),
            backfill: false,
        }
    }
}

impl Default for Hot {
    fn default() -> Self {
        Self {
            backend: HotBackend::default(),
            postgres: HotPostgres::default(),
            tables: HotTables::default(),
            days: 90,
            max_gb: Some(20),
            rehydrate_max_gb: 20,
            rehydrate_ttl_days: 14,
        }
    }
}

impl Default for HotPostgres {
    fn default() -> Self {
        Self {
            host: None,
            database: "push_audit".to_string(),
            auth: PostgresAuth::default(),
        }
    }
}

impl Default for Quota {
    fn default() -> Self {
        Self { max_gb: 500 }
    }
}

impl Default for Tiering {
    fn default() -> Self {
        Self {
            cool_after_days: Some(30),
            cold_after_days: Some(180),
            archive_after_days: None,
        }
    }
}

impl Default for Buffer {
    fn default() -> Self {
        Self {
            max_records: 1_000_000,
        }
    }
}

impl Default for Exports {
    fn default() -> Self {
        Self {
            allowed_targets: vec!["/var/push-audit-exports".to_string()],
            expiry_days: 30,
            label: "Confidential".to_string(),
        }
    }
}

impl AuditConfig {
    /// Reads the settings from JSON. Missing settings take their defaults.
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        serde_json::from_str(text).map_err(|error| ConfigError::Parse(error.to_string()))
    }

    /// Reads the file named by [`CONFIG_FILE_VARIABLE`]. Without the variable, audit is off.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let Some(path) = lookup(CONFIG_FILE_VARIABLE) else {
            return Ok(Self::default());
        };
        if path.is_empty() {
            return Err(ConfigError::Read("the variable is empty".to_string()));
        }
        let text =
            std::fs::read_to_string(&path).map_err(|error| ConfigError::Read(error.to_string()))?;
        Self::from_json(&text)
    }
}
