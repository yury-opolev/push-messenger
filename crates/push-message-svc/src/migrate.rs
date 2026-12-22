//! `push-message-svc migrate`: the migrations of `push_messaging` and the grants that follow
//! them, for a migration job whose identity owns the database.

use anyhow::Context;
use push_credentials::{AzureConfig, azure_for};
use push_store::{
    Connector, DatabaseTarget, DatabaseVars, grant_audit_drain_access_if,
    grant_messaging_runtime_access, is_principal_name, postgres_auth, tokens_for,
};
use tokio_util::sync::CancellationToken;

use crate::config::{ConfigError, problem};

/// The variable naming the role of the audit trail's sink writer.
const AUDIT_DRAIN_ROLE: &str = "PUSH_AUDIT_DRAIN_ROLE";
/// `1` skips the grant, with a warning, when the drain role does not exist yet. The bundled
/// PostgreSQL's init scripts do not rerun on an existing volume, and message-svc must still start.
const AUDIT_DRAIN_ROLE_OPTIONAL: &str = "PUSH_AUDIT_DRAIN_ROLE_OPTIONAL";

/// What `push-message-svc migrate` reads: the database variables, the identity,
/// `PUSH_DATABASE_RUNTIME_ROLE`, a role granted the use of the `messaging` schema when the
/// migrating identity is not the one the service runs as, and `PUSH_AUDIT_DRAIN_ROLE`, the
/// sink writer's role, granted only the audit outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateConfig {
    pub database: DatabaseTarget,
    pub azure: Option<AzureConfig>,
    pub runtime_role: Option<String>,
    pub audit_drain_role: Option<String>,
    pub audit_drain_optional: bool,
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
        let runtime_role = role(&lookup, "PUSH_DATABASE_RUNTIME_ROLE")?;
        let audit_drain_role = role(&lookup, AUDIT_DRAIN_ROLE)?;
        if let Some(drain) = audit_drain_role
            .as_ref()
            .filter(|drain| runtime_role.as_ref() == Some(*drain))
        {
            return Err(ConfigError::Invalid {
                name: AUDIT_DRAIN_ROLE,
                value: drain.clone(),
                reason: "must differ from PUSH_DATABASE_RUNTIME_ROLE: message-svc only queues audit records".to_owned(),
            });
        }
        Ok(Self {
            database,
            azure,
            runtime_role,
            audit_drain_role,
            audit_drain_optional: matches!(
                lookup(AUDIT_DRAIN_ROLE_OPTIONAL).as_deref().map(str::trim),
                Some("1" | "true")
            ),
        })
    }
}

/// A role variable: a principal name, or unset.
fn role(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<Option<String>, ConfigError> {
    match lookup(name).filter(|role| !role.trim().is_empty()) {
        None => Ok(None),
        Some(role) if is_principal_name(role.trim()) => Ok(Some(role.trim().to_owned())),
        Some(role) => Err(ConfigError::Invalid {
            name,
            value: role,
            reason: "expected 1 to 63 ASCII letters, digits, _ - . or @".to_owned(),
        }),
    }
}

/// `push-message-svc migrate`: applies the migrations of `push_messaging`. With
/// `PUSH_DATABASE_RUNTIME_ROLE` it grants that role the use of the `messaging` schema, but
/// only `INSERT` on the audit outbox, and
/// with `PUSH_AUDIT_DRAIN_ROLE` it grants that role the audit outbox. Then it returns. For a
/// migration job whose identity owns the database while the service runs as another
/// (`PUSH_RUN_MIGRATIONS=false`).
pub async fn migrate(config: MigrateConfig) -> anyhow::Result<()> {
    push_credentials::install_crypto_provider();
    let shutdown = CancellationToken::new();
    let azure = config
        .azure
        .as_ref()
        .map(AzureConfig::source)
        .transpose()
        .context("the Azure identity")?;
    let tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone())
        .await
        .context("PostgreSQL credentials")?;
    let connector = Connector::for_target(&config.database, tokens.as_ref())?;
    connector.migrate(&push_store::MIGRATOR, &[]).await?;
    if config.runtime_role.is_some() || config.audit_drain_role.is_some() {
        let pool = connector.single().await?;
        let granted = async {
            if let Some(role) = &config.runtime_role {
                grant_messaging_runtime_access(&pool, role).await?;
            }
            if let Some(role) = &config.audit_drain_role {
                let granted =
                    grant_audit_drain_access_if(&pool, role, config.audit_drain_optional).await?;
                if !granted {
                    tracing::warn!(
                        role = %role,
                        "the audit drain role does not exist, so it is not granted: create it \
                         (docs/audit-trail.md, Bundled PostgreSQL) and restart"
                    );
                }
            }
            anyhow::Ok(())
        }
        .await;
        pool.close().await;
        granted?;
    }
    shutdown.cancel();
    tracing::info!("push_messaging is migrated");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    const URL: (&str, &str) = ("PUSH_DATABASE_URL", "postgres://owner@db/push_messaging");

    #[test]
    fn the_drain_role_is_read_beside_the_runtime_role() {
        let config = MigrateConfig::from_lookup(lookup(&[
            URL,
            ("PUSH_DATABASE_RUNTIME_ROLE", " push_runtime "),
            (AUDIT_DRAIN_ROLE, "push_audit_drain"),
        ]))
        .unwrap();

        assert_eq!(config.runtime_role.as_deref(), Some("push_runtime"));
        assert_eq!(config.audit_drain_role.as_deref(), Some("push_audit_drain"));
        let unset = MigrateConfig::from_lookup(lookup(&[URL, (AUDIT_DRAIN_ROLE, " ")])).unwrap();
        assert_eq!(unset.audit_drain_role, None);
    }

    #[test]
    fn a_drain_role_that_is_not_a_principal_name_is_refused() {
        let refused = MigrateConfig::from_lookup(lookup(&[URL, (AUDIT_DRAIN_ROLE, "drain\"; --")]))
            .unwrap_err();

        assert!(refused.to_string().contains(AUDIT_DRAIN_ROLE), "{refused}");
    }

    #[test]
    fn a_missing_drain_role_is_skipped_only_when_asked() {
        let strict =
            MigrateConfig::from_lookup(lookup(&[URL, (AUDIT_DRAIN_ROLE, "push_audit")])).unwrap();
        let soft = MigrateConfig::from_lookup(lookup(&[
            URL,
            (AUDIT_DRAIN_ROLE, "push_audit"),
            (AUDIT_DRAIN_ROLE_OPTIONAL, "1"),
        ]))
        .unwrap();
        let off =
            MigrateConfig::from_lookup(lookup(&[URL, (AUDIT_DRAIN_ROLE_OPTIONAL, "0")])).unwrap();

        assert!(!strict.audit_drain_optional);
        assert!(soft.audit_drain_optional);
        assert!(!off.audit_drain_optional);
    }

    #[test]
    fn the_drain_role_must_not_be_the_runtime_role() {
        let refused = MigrateConfig::from_lookup(lookup(&[
            URL,
            ("PUSH_DATABASE_RUNTIME_ROLE", "push_runtime"),
            (AUDIT_DRAIN_ROLE, "push_runtime"),
        ]))
        .unwrap_err();

        assert!(refused.to_string().contains("must differ"), "{refused}");
    }
}
