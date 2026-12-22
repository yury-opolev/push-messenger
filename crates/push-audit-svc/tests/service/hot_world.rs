//! PostgreSQL with the hot database `push_audit`, migrated and granted as its owner.

use push_audit_svc::hot::Hot;
use push_audit_svc::hot::schema::{HOT_MIGRATOR, HotRoles, grant_hot_access};
use push_store::Connector;
use sqlx::PgPool;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};

pub struct HotWorld {
    _container: ContainerAsync<Postgres>,
    /// The database as its owner, which owns the schema.
    pub owner: PgPool,
    pub owner_url: String,
    /// The service's login: a member of the three group roles that does not inherit them.
    pub login_url: String,
    pub chat_url: String,
    pub roles: HotRoles,
}

impl HotWorld {
    /// The database, migrated and granted.
    pub async fn new() -> HotWorld {
        let world = HotWorld::bare().await;
        world.migrate().await;
        world
    }

    /// The database and its roles, before anything is migrated.
    pub async fn bare() -> HotWorld {
        let container = Postgres::default()
            .with_tag("17-alpine")
            .start()
            .await
            .expect("start a Postgres container (is Docker running?)");
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let server = format!("127.0.0.1:{port}");
        let admin = PgPool::connect(&format!("postgres://postgres:postgres@{server}/postgres"))
            .await
            .unwrap();
        let mut statements = vec!["CREATE DATABASE push_messaging".to_owned()];
        statements.extend(role_statements("audit-secret", "owner-secret"));
        statements.push("CREATE ROLE chat LOGIN PASSWORD 'chat-secret'".to_owned());
        for statement in statements {
            sqlx::query(&statement).execute(&admin).await.unwrap();
        }
        admin.close().await;
        let owner_url = format!("postgres://push_audit_owner:owner-secret@{server}/push_audit");
        HotWorld {
            _container: container,
            owner: PgPool::connect(&owner_url).await.unwrap(),
            owner_url,
            login_url: format!("postgres://push_audit:audit-secret@{server}/push_audit"),
            chat_url: format!("postgres://chat:chat-secret@{server}/push_audit"),
            roles: HotRoles::default(),
        }
    }

    /// Migrates and grants as the owner. Running it again changes nothing.
    pub async fn migrate(&self) {
        HOT_MIGRATOR.run(&self.owner).await.unwrap();
        grant_hot_access(&self.owner, &self.roles).await.unwrap();
    }

    pub fn connector(&self) -> Connector {
        Connector::from_url(&self.login_url).unwrap()
    }

    /// One connection of the login, acting as `role`.
    pub async fn acting_as(&self, role: &str) -> PgPool {
        self.connector().with_role(role).single().await.unwrap()
    }

    pub async fn hot(&self) -> Hot {
        Hot::postgres(&self.connector(), &self.roles)
    }

    /// Drops every partition and marker, as a lost or wiped hot database does.
    pub async fn wipe(&self) {
        let partitions: Vec<String> = sqlx::query_scalar(
            "SELECT child.relname::text FROM pg_inherits link \
             JOIN pg_class child ON child.oid = link.inhrelid \
             WHERE link.inhparent = 'audit.record'::regclass",
        )
        .fetch_all(&self.owner)
        .await
        .unwrap();
        for partition in partitions {
            let drop = format!("DROP TABLE audit.{partition}");
            sqlx::query(&drop).execute(&self.owner).await.unwrap();
        }
        sqlx::query("DELETE FROM audit.loaded_day")
            .execute(&self.owner)
            .await
            .unwrap();
    }

    pub async fn rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM audit.record")
            .fetch_one(&self.owner)
            .await
            .unwrap()
    }
}

/// The statements of the chart's `audit-roles.sql`, which its init script runs with psql, with
/// the two password variables filled in. Each runs alone, as `CREATE DATABASE` needs.
pub fn role_statements(login_password: &str, owner_password: &str) -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/helm/push-messenger/files/postgres/audit-roles.sql");
    let script = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("the roles SQL must exist at {path:?}: {error}"));
    let code: String = script
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(":'login_password'", &format!("'{login_password}'"))
        .replace(":'owner_password'", &format!("'{owner_password}'"));
    code.split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The SQLSTATE of a refused statement.
pub fn state(error: sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(|error| error.code().map(|code| code.to_string()))
        .unwrap_or_else(|| error.to_string())
}
