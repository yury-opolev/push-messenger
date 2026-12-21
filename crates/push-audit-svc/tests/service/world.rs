//! PostgreSQL with message-svc's database, migrated as `push-message-svc migrate` does.

use std::time::Duration;

use push_audit::canonical_json;
use push_audit_svc::archive::ArchiveError;
use push_audit_svc::archive::ledger::{Ledger, PartAck};
use push_audit_svc::drain::Drain;
use sqlx::postgres::PgConnectOptions;
use sqlx::{PgConnection, PgPool};
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};

use crate::common::record;

pub struct World {
    _container: ContainerAsync<Postgres>,
    /// The database as its owner, to queue records as message-svc does.
    pub owner: PgPool,
    pub owner_url: String,
    pub drain_url: String,
    pub runtime_url: String,
}

impl World {
    /// Postgres with `push_messaging`, migrated with a runtime role and the drain role.
    pub async fn new() -> World {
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
        for statement in [
            "CREATE ROLE push_audit_drain LOGIN PASSWORD 'drain-secret'",
            "CREATE ROLE push_runtime LOGIN PASSWORD 'runtime-secret'",
            "CREATE DATABASE push_messaging",
        ] {
            sqlx::query(statement).execute(&admin).await.unwrap();
        }
        admin.close().await;
        let owner_url = format!("postgres://postgres:postgres@{server}/push_messaging");
        let world = World {
            _container: container,
            owner: PgPool::connect_lazy(&owner_url).unwrap(),
            drain_url: format!("postgres://push_audit_drain:drain-secret@{server}/push_messaging"),
            runtime_url: format!("postgres://push_runtime:runtime-secret@{server}/push_messaging"),
            owner_url,
        };
        world.migrate().await;
        world
    }

    /// Runs `push-message-svc migrate` with both roles.
    pub async fn migrate(&self) {
        let variables = [
            ("PUSH_DATABASE_URL", self.owner_url.clone()),
            ("PUSH_DATABASE_RUNTIME_ROLE", "push_runtime".to_string()),
            ("PUSH_AUDIT_DRAIN_ROLE", "push_audit_drain".to_string()),
        ];
        let lookup = move |name: &str| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        };
        let config = push_message_svc::MigrateConfig::from_lookup(lookup).unwrap();
        push_message_svc::migrate(config).await.unwrap();
    }

    pub fn drain_options(&self) -> PgConnectOptions {
        self.drain_url.parse().unwrap()
    }

    pub async fn drain(&self) -> Drain {
        Drain::connect(&self.drain_options()).await.unwrap()
    }

    pub async fn outbox(&self) -> Vec<i64> {
        sqlx::query_scalar("SELECT id FROM messaging.audit_outbox ORDER BY id")
            .fetch_all(&self.owner)
            .await
            .unwrap()
    }

    /// Waits until the outbox is empty, for at most fifteen seconds.
    pub async fn drained(&self) {
        for _ in 0..300 {
            if self.outbox().await.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Ends every session of the drain role, as a lost connection does.
    pub async fn terminate_drainers(&self) {
        sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE usename = 'push_audit_drain'",
        )
        .execute(&self.owner)
        .await
        .unwrap();
    }
}

/// Queues a record as message-svc does, and returns its row id.
pub async fn queue(connection: &mut PgConnection, subject: u128) -> i64 {
    let record = record(subject);
    let payload = canonical_json(&serde_json::to_value(&record).unwrap()).unwrap();
    sqlx::query_scalar(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES (now(), 'opt_out.changed', $1, $2) RETURNING id",
    )
    .bind(payload)
    .bind(&record.config_version)
    .fetch_one(connection)
    .await
    .unwrap()
}

pub async fn ready_ids(drain: &mut Drain) -> Vec<i64> {
    let ready = drain.ready(100).await.unwrap();
    ready.iter().map(|queued| queued.id).collect()
}

/// Acknowledges `ids` as one part of 2026-12-20, named after its first row.
pub async fn ack(drain: &mut Drain, ids: &[i64], generation: i64) -> Result<(), ArchiveError> {
    let part = PartAck {
        shard: 0,
        day: "2026-12-20".parse().unwrap(),
        name: format!("part-{}", ids.first().copied().unwrap_or_default()),
        outbox: ids.to_vec(),
    };
    drain.acknowledge(&part, generation).await
}
