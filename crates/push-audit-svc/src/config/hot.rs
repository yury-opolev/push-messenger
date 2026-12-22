//! The settings of the hot store: its database, its roles and how long it keeps days.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `PUSH_AUDIT_HOT_DATABASE_URL` | The hot database, as the service's login. |
//! | `PUSH_AUDIT_HOT_WRITER_ROLE` | The role that inserts. Default `push_audit_writer`. |
//! | `PUSH_AUDIT_HOT_EXPORT_ROLE` | The role that reads. Default `push_audit_export`. |
//! | `PUSH_AUDIT_HOT_MAINTENANCE_ROLE` | The role that makes and drops partitions. Default `push_audit_maintenance`. |
//! | `PUSH_AUDIT_HOT_KEYS_ROLE` | The role that holds the data keys. Default `push_audit_keys`. |
//!
//! In Entra mode the database is named by `PUSH_AUDIT_HOT_DATABASE_HOST`, `_PORT`, `_NAME`,
//! `_USER` and `_CA_FILE` instead of the URL. The name defaults to `audit.hot.postgres.database`.

use push_audit::{AuditConfig, HotBackend};
use push_credentials::AuthMode;
use push_store::{DatabaseTarget, DatabaseVars, is_principal_name};

use super::hot_tables::TablesTarget;
use super::{StartupError, problem};
use crate::hot::keeper::Limits;
use crate::hot::schema::HotRoles;

pub const HOT_DATABASE: DatabaseVars = DatabaseVars {
    url: "PUSH_AUDIT_HOT_DATABASE_URL",
    host: "PUSH_AUDIT_HOT_DATABASE_HOST",
    port: "PUSH_AUDIT_HOT_DATABASE_PORT",
    name: "PUSH_AUDIT_HOT_DATABASE_NAME",
    user: "PUSH_AUDIT_HOT_DATABASE_USER",
    ca_file: "PUSH_AUDIT_HOT_DATABASE_CA_FILE",
    default_name: "push_audit",
};

pub(super) const WRITER_ROLE: &str = "PUSH_AUDIT_HOT_WRITER_ROLE";
pub(super) const EXPORT_ROLE: &str = "PUSH_AUDIT_HOT_EXPORT_ROLE";
const MAINTENANCE_ROLE: &str = "PUSH_AUDIT_HOT_MAINTENANCE_ROLE";
const KEYS_ROLE: &str = "PUSH_AUDIT_HOT_KEYS_ROLE";

/// Where the hot store is.
#[derive(Debug)]
pub enum HotTarget {
    Postgres(DatabaseTarget),
    Tables(TablesTarget),
}

/// The hot store as push-audit runs it. `target` is `None` when the backend is `none`.
#[derive(Debug)]
pub struct HotConfig {
    pub target: Option<HotTarget>,
    pub roles: HotRoles,
    pub limits: Limits,
}

impl HotConfig {
    /// How the hot database is signed in to.
    pub fn mode(&self) -> AuthMode {
        match &self.target {
            Some(HotTarget::Postgres(database)) => database.mode(),
            _ => AuthMode::Password,
        }
    }

    /// The roles of the hot store, from their variables.
    pub fn roles_from(lookup: &dyn Fn(&str) -> Option<String>) -> Result<HotRoles, StartupError> {
        roles(lookup)
    }

    /// Reads the settings. The hot database must not be message-svc's.
    pub fn from_lookup(
        lookup: &dyn Fn(&str) -> Option<String>,
        audit: &AuditConfig,
        mode: AuthMode,
        messaging: &DatabaseTarget,
    ) -> Result<HotConfig, StartupError> {
        let hot = &audit.hot;
        let limits = Limits {
            days: hot.days,
            max_bytes: hot
                .max_gb
                .and_then(|gb| u64::try_from(gb).ok())
                .map(|gb| gb << 30),
        };
        let target = match hot.backend {
            HotBackend::None => None,
            HotBackend::Tables => Some(HotTarget::Tables(TablesTarget::from_lookup(
                lookup,
                &hot.tables,
            )?)),
            HotBackend::Postgres => {
                let named = |name: &str| {
                    lookup(name).or_else(|| {
                        (name == HOT_DATABASE.name).then(|| hot.postgres.database.clone())
                    })
                };
                let target = DatabaseTarget::from_lookup(&named, mode, &HOT_DATABASE, None)
                    .map_err(problem)?;
                distinct(&target, messaging)?;
                Some(HotTarget::Postgres(target))
            }
        };
        Ok(HotConfig {
            target,
            roles: roles(lookup)?,
            limits,
        })
    }
}

fn roles(lookup: &dyn Fn(&str) -> Option<String>) -> Result<HotRoles, StartupError> {
    let defaults = HotRoles::default();
    Ok(HotRoles {
        writer: role(lookup, WRITER_ROLE, defaults.writer)?,
        export: role(lookup, EXPORT_ROLE, defaults.export)?,
        maintenance: role(lookup, MAINTENANCE_ROLE, defaults.maintenance)?,
        keys: role(lookup, KEYS_ROLE, defaults.keys)?,
    })
}

fn role(
    lookup: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
    default: String,
) -> Result<String, StartupError> {
    let Some(value) = lookup(name)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        return Ok(default);
    };
    if is_principal_name(&value) {
        return Ok(value);
    }
    Err(StartupError::Invalid {
        name,
        reason: "expected 1 to 63 ASCII letters, digits, _ - . or @".into(),
    })
}

/// Two databases with one name would share one `_sqlx_migrations` table.
fn distinct(hot: &DatabaseTarget, messaging: &DatabaseTarget) -> Result<(), StartupError> {
    if database_name(hot) != database_name(messaging) {
        return Ok(());
    }
    Err(StartupError::Invalid {
        name: HOT_DATABASE.name,
        reason: "must differ from the messaging database: each has its own migrations".into(),
    })
}

fn database_name(target: &DatabaseTarget) -> Option<String> {
    match target {
        DatabaseTarget::Entra(database) => Some(database.name.clone()),
        DatabaseTarget::Url(url) => url::Url::parse(url)
            .ok()
            .map(|url| url.path().trim_start_matches('/').to_string()),
    }
}
