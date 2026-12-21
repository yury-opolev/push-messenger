//! The hot store in PostgreSQL. One login serves three pools, each acting as the group role
//! of its job (`SET ROLE` at connect): see [`super::schema`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use push_audit::Hash;
use push_audit::record::Day;
use push_store::{Connector, StoreOptions};
use sqlx::PgPool;
use uuid::Uuid;

use super::query::ActorRole;
use super::schema::HotRoles;
use super::{
    Hot, HotDay, HotError, HotLine, HotMaintenance, HotReader, HotWriter, LoadedDay, Query, sql,
};

/// The most rows one INSERT carries.
const BATCH: usize = 500;

pub struct PgHot {
    writer: PgPool,
    export: PgPool,
    maintenance: PgPool,
}

impl PgHot {
    /// Opens the pools of the three roles. The login must be a member of each.
    pub async fn connect(connector: &Connector, roles: &HotRoles) -> Result<PgHot, HotError> {
        let writer = StoreOptions {
            max_connections: 2,
            ..StoreOptions::default()
        };
        let export = StoreOptions {
            max_connections: 4,
            statement_timeout: Duration::from_secs(300),
            ..StoreOptions::default()
        };
        let maintenance = StoreOptions {
            max_connections: 1,
            ..StoreOptions::default()
        };
        Ok(PgHot {
            writer: open(connector, &roles.writer, writer).await?,
            export: open(connector, &roles.export, export).await?,
            maintenance: open(connector, &roles.maintenance, maintenance).await?,
        })
    }
}

impl Hot {
    /// The hot store in PostgreSQL.
    pub async fn postgres(connector: &Connector, roles: &HotRoles) -> Result<Hot, HotError> {
        let store = Arc::new(PgHot::connect(connector, roles).await?);
        Ok(Hot::new(store.clone(), store.clone(), store))
    }
}

async fn open(connector: &Connector, role: &str, store: StoreOptions) -> Result<PgPool, HotError> {
    Ok(connector.clone().with_role(role).pool(&store).await?)
}

/// The columns of a batch, one array for each.
#[derive(Default)]
struct Columns {
    days: Vec<NaiveDate>,
    shards: Vec<i32>,
    seqs: Vec<i64>,
    ids: Vec<Uuid>,
    conversations: Vec<Option<Uuid>>,
    actors: Vec<Uuid>,
    kinds: Vec<String>,
    times: Vec<DateTime<Utc>>,
    members: Vec<Option<String>>,
    lines: Vec<String>,
}

impl Columns {
    fn of(lines: &[HotLine]) -> Result<Columns, HotError> {
        let mut columns = Columns::default();
        for line in lines {
            columns.days.push(line.day.0);
            columns.shards.push(number(line.shard)?);
            columns.seqs.push(number(line.seq)?);
            columns.ids.push(line.record_id);
            columns.conversations.push(line.conversation_id);
            columns.actors.push(line.actor_id);
            columns.kinds.push(line.kind.clone());
            columns.times.push(line.occurred_at);
            columns.members.push(line.members.as_deref().map(array));
            columns.lines.push(line.text.clone());
        }
        Ok(columns)
    }
}

fn number<T: TryInto<U>, U>(value: T) -> Result<U, HotError> {
    value
        .try_into()
        .map_err(|_| HotError::Unreadable("a number does not fit its column".into()))
}

/// A list of ids as the text of a PostgreSQL array.
fn array(members: &[Uuid]) -> String {
    let ids: Vec<String> = members.iter().map(Uuid::to_string).collect();
    format!("{{{}}}", ids.join(","))
}

#[async_trait]
impl HotWriter for PgHot {
    async fn insert(&self, lines: &[HotLine]) -> Result<(), HotError> {
        for batch in lines.chunks(BATCH) {
            let columns = Columns::of(batch)?;
            sqlx::query(sql::INSERT)
                .bind(columns.days)
                .bind(columns.shards)
                .bind(columns.seqs)
                .bind(columns.ids)
                .bind(columns.conversations)
                .bind(columns.actors)
                .bind(columns.kinds)
                .bind(columns.times)
                .bind(columns.members)
                .bind(columns.lines)
                .execute(&self.writer)
                .await?;
        }
        Ok(())
    }

    async fn mark_loaded(&self, day: &LoadedDay) -> Result<(), HotError> {
        sqlx::query(sql::MARK_LOADED)
            .bind(day.day.0)
            .bind(number::<_, i32>(day.shard)?)
            .bind(day.manifest.to_string())
            .bind(number::<_, i64>(day.records)?)
            .execute(&self.writer)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl HotReader for PgHot {
    async fn candidates(&self, query: &Query) -> Result<Vec<HotLine>, HotError> {
        let (actor, role) = match query.actor {
            Some((actor, role)) => (Some(actor), role),
            None => (None, ActorRole::Both),
        };
        let texts: Vec<String> = sqlx::query_scalar(sql::CANDIDATES)
            .bind(query.from.0)
            .bind(query.to.0)
            .bind(query.conversation)
            .bind(actor)
            .bind(role != ActorRole::Member)
            .bind(role != ActorRole::Author)
            .fetch_all(&self.export)
            .await?;
        texts.iter().map(|text| HotLine::parse(text)).collect()
    }
}

#[async_trait]
impl HotMaintenance for PgHot {
    async fn ensure_days(&self, from: Day, to: Day) -> Result<(), HotError> {
        sqlx::query(sql::ENSURE_DAYS)
            .bind(from.0)
            .bind(to.0)
            .execute(&self.maintenance)
            .await?;
        Ok(())
    }

    async fn days(&self) -> Result<Vec<HotDay>, HotError> {
        let rows: Vec<(NaiveDate, i64, Option<String>)> = sqlx::query_as(sql::DAYS)
            .fetch_all(&self.maintenance)
            .await?;
        rows.into_iter()
            .map(|(day, bytes, manifest)| {
                let manifest = manifest
                    .map(|text| text.parse::<Hash>())
                    .transpose()
                    .map_err(|error| HotError::Unreadable(error.to_string()))?;
                Ok(HotDay {
                    day: Day(day),
                    bytes: number(bytes)?,
                    manifest,
                })
            })
            .collect()
    }

    async fn drop_day(&self, day: Day) -> Result<(), HotError> {
        sqlx::query(sql::DROP_DAY)
            .bind(day.0)
            .execute(&self.maintenance)
            .await?;
        Ok(())
    }
}
