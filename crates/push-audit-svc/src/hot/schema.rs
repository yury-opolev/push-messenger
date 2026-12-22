//! The schema of the hot database and the access of its roles.
//!
//! The migrating identity owns the schema. The service signs in as one login and switches to
//! a group role for each job (`SET ROLE`): the writer inserts and cannot read, the export
//! reads and cannot write, and maintenance only runs the functions that create and drop
//! partitions. That separates code paths, not a compromised process: the archive stays the
//! record.

use anyhow::Context;
use push_credentials::{AzureConfig, azure_for};
use push_store::{
    Connector, DatabaseTarget, DatabaseVars, is_principal_name, postgres_auth, tokens_for,
};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::config::{HotConfig, problem};

/// The migrations of the hot database. It is a database of its own, so it is numbered from 1.
pub static HOT_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

/// `push-audit migrate`: applies the migrations of the hot database and the grants of its
/// roles, as the identity that owns the database (`PUSH_DATABASE_*`), then returns.
pub async fn migrate(lookup: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<()> {
    push_credentials::install_crypto_provider();
    if let Ok(audit) = push_audit::AuditConfig::from_lookup(lookup)
        && audit.hot.backend == push_audit::HotBackend::Tables
    {
        tracing::info!("the hot store is in Azure Table Storage: there is no database to migrate");
        return Ok(());
    }
    let mode = postgres_auth(lookup).map_err(problem)?;
    let owner = DatabaseVars::own("push_audit");
    let database = DatabaseTarget::from_lookup(lookup, mode, &owner, None).map_err(problem)?;
    let roles = HotConfig::roles_from(lookup)?;
    let azure = azure_for(lookup, &[database.mode()]).map_err(problem)?;
    let azure = azure.as_ref().map(AzureConfig::source).transpose()?;
    let shutdown = CancellationToken::new();
    let tokens = tokens_for(&database, azure.as_ref(), shutdown.clone())
        .await
        .context("PostgreSQL credentials")?;
    let connector = Connector::for_target(&database, tokens.as_ref())?;
    connector.migrate(&HOT_MIGRATOR, &[]).await?;
    let pool = connector.single().await?;
    let granted = grant_hot_access(&pool, &roles).await;
    pool.close().await;
    granted?;
    shutdown.cancel();
    tracing::info!("the hot store's database is migrated");
    Ok(())
}

/// The group roles of the hot store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotRoles {
    pub writer: String,
    pub export: String,
    pub maintenance: String,
    /// Holds the data keys of crypto-shredding. It needs to exist only with `erasure: cryptoShred`.
    pub keys: String,
}

impl Default for HotRoles {
    fn default() -> Self {
        HotRoles {
            writer: "push_audit_writer".into(),
            export: "push_audit_export".into(),
            maintenance: "push_audit_maintenance".into(),
            keys: "push_audit_keys".into(),
        }
    }
}

/// Grants each role what it needs and nothing else. Run it as the owner after every
/// migration. Idempotent.
pub async fn grant_hot_access(pool: &PgPool, roles: &HotRoles) -> Result<(), sqlx::Error> {
    let grants = hot_grants(roles)?;
    let mut transaction = pool.begin().await?;
    sqlx::raw_sql(&grants).execute(&mut *transaction).await?;
    transaction.commit().await
}

/// The statements of [`grant_hot_access`]. The keys role is granted only if it exists, so a
/// deployment without crypto-shredding needs no such role.
pub fn hot_grants(roles: &HotRoles) -> Result<String, sqlx::Error> {
    let HotRoles {
        writer,
        export,
        maintenance,
        keys,
    } = roles;
    let names = [writer, export, maintenance, keys];
    if !names.iter().all(|name| is_principal_name(name)) {
        return Err(sqlx::Error::Configuration(
            "a hot store role name is not valid".into(),
        ));
    }
    let all = format!("\"{writer}\", \"{export}\", \"{maintenance}\"");
    Ok(format!(
        "GRANT USAGE ON SCHEMA audit TO {all}; \
         REVOKE ALL ON audit.record, audit.loaded_day, audit.data_key, audit.key_destruction FROM {all}; \
         GRANT INSERT ON audit.record, audit.loaded_day TO \"{writer}\"; \
         GRANT SELECT ON audit.record, audit.loaded_day TO \"{export}\"; \
         GRANT EXECUTE ON FUNCTION audit.create_day(date), audit.drop_day(date), \
             audit.day_status(), audit.reset_day(date), \
             audit.extend_loan(date, timestamptz), audit.drop_expired_loan(date), \
             audit.expire_subject(uuid, date), audit.family_sizes() TO \"{maintenance}\"; \
         DO $keys$ BEGIN IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{keys}') THEN \
             GRANT USAGE ON SCHEMA audit TO \"{keys}\"; \
             REVOKE ALL ON audit.record, audit.loaded_day, audit.data_key, audit.key_destruction \
                 FROM \"{keys}\"; \
             GRANT SELECT, INSERT, DELETE ON audit.data_key TO \"{keys}\"; \
             GRANT SELECT, INSERT ON audit.key_destruction TO \"{keys}\"; \
             GRANT UPDATE (recorded_at) ON audit.key_destruction TO \"{keys}\"; \
         END IF; END $keys$"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrate_with_the_tables_backend_has_nothing_to_do() {
        let settings = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            settings.path(),
            r#"{"hot": {"backend": "tables", "tables": {"account": "pushaudit"}}}"#,
        )
        .unwrap();
        let path = settings.path().to_str().unwrap().to_string();
        let lookup = |name: &str| (name == push_audit::CONFIG_FILE_VARIABLE).then(|| path.clone());

        migrate(&lookup).await.unwrap();
    }

    #[test]
    fn hot_grants_refuses_bad_role_names() {
        let bad = HotRoles {
            export: "export\"; DROP SCHEMA audit; --".into(),
            ..HotRoles::default()
        };
        let public = HotRoles {
            writer: "public".into(),
            ..HotRoles::default()
        };

        assert!(hot_grants(&bad).is_err());
        assert!(hot_grants(&public).is_err());
        assert!(hot_grants(&HotRoles::default()).unwrap().contains("INSERT"));
    }
}
