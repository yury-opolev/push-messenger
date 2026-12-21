//! The ledger in the messaging database, on the drainer's own connection.
//!
//! Each decision runs in one transaction that locks the lease row and checks the generation
//! first. So a decision of a former drainer is refused, and a new drainer's generation waits
//! until a decision in progress commits.

use std::collections::HashSet;

use async_trait::async_trait;
use futures_util::TryStreamExt;
use push_audit::Hash;
use push_audit::record::Day;
use sqlx::postgres::PgRow;
use sqlx::{Connection, PgConnection, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::archive::ArchiveError;
use crate::archive::family_size::FamilySizes;
use crate::archive::ledger::{ChainStart, FinalizedDay, Ledger, PartAck};
use crate::drain::Drain;

/// Deletes the rows of a part. The outbox's trigger frees what they counted against the
/// bound, once for each row deleted.
const REMOVE: &str = "DELETE FROM messaging.audit_outbox WHERE id = ANY($1)";

/// Replaces the family sizes of a day.
const RECORD_SIZES: &str = "INSERT INTO messaging.audit_day_family (shard, day, family, bytes, records) \
    SELECT $1, $2, family, bytes, records FROM UNNEST($3::text[], $4::bigint[], $5::bigint[]) \
        AS sizes(family, bytes, records) \
    ON CONFLICT (shard, day, family) DO UPDATE SET bytes = EXCLUDED.bytes, records = EXCLUDED.records";

const DAY: &str = "SELECT day, manifest_hash, generation, parts \
    FROM messaging.audit_finalized_day WHERE shard = $1";

#[async_trait]
impl Ledger for Drain {
    async fn chain_start(&mut self, shard: u32) -> Result<Option<ChainStart>, ArchiveError> {
        recorded_start(&mut self.connection, shard).await
    }

    async fn start_chain(
        &mut self,
        start: ChainStart,
        generation: i64,
    ) -> Result<ChainStart, ArchiveError> {
        let mut transaction = self.connection.begin().await.map_err(failed)?;
        let decided = start_chain_in(&mut transaction, start, generation).await;
        settle(transaction, decided).await?;
        let recorded = recorded_start(&mut self.connection, start.shard).await?;
        recorded.ok_or_else(|| ArchiveError::Ledger("the chain start was not recorded".into()))
    }

    async fn acked_parts(&mut self, shard: u32) -> Result<Vec<(Day, String)>, ArchiveError> {
        let rows: Vec<(chrono::NaiveDate, String)> = sqlx::query_as(
            "SELECT day, part FROM messaging.audit_acked_part WHERE shard = $1 \
             ORDER BY day, part",
        )
        .bind(shard_number(shard)?)
        .fetch_all(&mut self.connection)
        .await
        .map_err(failed)?;
        Ok(rows
            .into_iter()
            .map(|(day, part)| (Day(day), part))
            .collect())
    }

    async fn latest_day(&mut self, shard: u32) -> Result<Option<FinalizedDay>, ArchiveError> {
        let query = format!("{DAY} ORDER BY day DESC LIMIT 1");
        let row = sqlx::query(&query)
            .bind(shard_number(shard)?)
            .fetch_optional(&mut self.connection)
            .await
            .map_err(failed)?;
        row.map(|row| finalized(shard, &row)).transpose()
    }

    async fn finalized_day(
        &mut self,
        shard: u32,
        day: Day,
    ) -> Result<Option<FinalizedDay>, ArchiveError> {
        let query = format!("{DAY} AND day = $2");
        let row = sqlx::query(&query)
            .bind(shard_number(shard)?)
            .bind(day.0)
            .fetch_optional(&mut self.connection)
            .await
            .map_err(failed)?;
        row.map(|row| finalized(shard, &row)).transpose()
    }

    async fn acknowledge(&mut self, part: &PartAck, generation: i64) -> Result<(), ArchiveError> {
        let mut transaction = self.connection.begin().await.map_err(failed)?;
        let decided = acknowledge_in(&mut transaction, part, generation).await;
        settle(transaction, decided).await
    }

    async fn finalize(&mut self, day: &FinalizedDay) -> Result<(), ArchiveError> {
        let mut transaction = self.connection.begin().await.map_err(failed)?;
        let decided = finalize_in(&mut transaction, day).await;
        settle(transaction, decided).await
    }

    async fn record_sizes(
        &mut self,
        shard: u32,
        day: Day,
        sizes: &FamilySizes,
    ) -> Result<(), ArchiveError> {
        let (families, bytes, records) = sizes.columns();
        sqlx::query(RECORD_SIZES)
            .bind(shard_number(shard)?)
            .bind(day.0)
            .bind(families)
            .bind(bytes)
            .bind(records)
            .execute(&mut self.connection)
            .await
            .map_err(failed)?;
        Ok(())
    }
}

impl Drain {
    /// Adds the row of a finalized day that the archive holds and the ledger lost, if the
    /// lease still has generation `lease`. The row keeps the generation that wrote the
    /// manifest. Like finalizing, it takes over the acknowledged parts of the day. A day that
    /// is recorded already is left as it is: a rebuild only adds. In the same transaction it
    /// deletes the outbox rows of the records in `archived`, which a restored database queues
    /// again, so they are not drained twice. Returns how many rows it deleted.
    pub async fn restore_day(
        &mut self,
        day: &FinalizedDay,
        lease: i64,
        archived: &[Uuid],
    ) -> Result<u64, ArchiveError> {
        let mut transaction = self.connection.begin().await.map_err(failed)?;
        let mut removed = 0;
        let decided = restore_in(&mut transaction, day, lease, archived)
            .await
            .map(|count| removed = count);
        settle(transaction, decided).await?;
        Ok(removed)
    }

    /// How many outbox rows hold a record of `archived`.
    pub async fn archived_in_outbox(&mut self, archived: &[Uuid]) -> Result<u64, ArchiveError> {
        let rows = outbox_rows(&mut self.connection, archived).await?;
        Ok(rows.len() as u64)
    }
}

async fn restore_in(
    transaction: &mut PgConnection,
    day: &FinalizedDay,
    lease: i64,
    archived: &[Uuid],
) -> Result<u64, ArchiveError> {
    leased(transaction, lease).await?;
    sqlx::query(
        "WITH acked AS (DELETE FROM messaging.audit_acked_part \
             WHERE shard = $1 AND day = $2 RETURNING part) \
         INSERT INTO messaging.audit_finalized_day \
             (shard, day, manifest_hash, generation, parts) \
         SELECT $1, $2, $3, $4, coalesce((SELECT array_agg(part ORDER BY part) FROM acked), \
             ARRAY[]::text[]) \
         ON CONFLICT DO NOTHING",
    )
    .bind(shard_number(day.shard)?)
    .bind(day.day.0)
    .bind(day.manifest.to_string())
    .bind(day.generation)
    .execute(&mut *transaction)
    .await
    .map_err(failed)?;
    let rows = outbox_rows(transaction, archived).await?;
    sqlx::query(REMOVE)
        .bind(&rows)
        .execute(transaction)
        .await
        .map_err(failed)?;
    Ok(rows.len() as u64)
}

/// The ids of the outbox rows whose record is one of `archived`. It reads the outbox once, in a
/// stream, and decides by each record's own id. The outbox is bounded by the buffer, so one pass
/// costs about as much as the batch of one drain.
async fn outbox_rows(
    connection: &mut PgConnection,
    archived: &[Uuid],
) -> Result<Vec<i64>, ArchiveError> {
    let wanted: HashSet<Uuid> = archived.iter().copied().collect();
    let mut found = Vec::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    let mut rows =
        sqlx::query_as::<_, (i64, String)>("SELECT id, payload FROM messaging.audit_outbox")
            .fetch(&mut *connection);
    while let Some((id, payload)) = rows.try_next().await.map_err(failed)? {
        if record_id(&payload).is_some_and(|record| wanted.contains(&record)) {
            found.push(id);
        }
    }
    Ok(found)
}
fn record_id(payload: &str) -> Option<Uuid> {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()?
        .get("id")?
        .as_str()?
        .parse()
        .ok()
}
/// Commits a decision, or rolls it back at once, so a refused decision never keeps the lease
/// row locked.
pub(crate) async fn settle(
    transaction: Transaction<'_, Postgres>,
    decided: Result<(), ArchiveError>,
) -> Result<(), ArchiveError> {
    match decided {
        Ok(()) => transaction.commit().await.map_err(failed),
        Err(refused) => {
            if let Err(error) = transaction.rollback().await {
                tracing::warn!(error = %error, "a refused ledger decision did not roll back");
            }
            Err(refused)
        }
    }
}

async fn start_chain_in(
    transaction: &mut PgConnection,
    start: ChainStart,
    generation: i64,
) -> Result<(), ArchiveError> {
    leased(transaction, generation).await?;
    sqlx::query(
        "INSERT INTO messaging.audit_chain_start (shard, day, genesis, generation) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (shard) DO NOTHING",
    )
    .bind(shard_number(start.shard)?)
    .bind(start.day.0)
    .bind(start.genesis.to_string())
    .bind(generation)
    .execute(transaction)
    .await
    .map_err(failed)?;
    Ok(())
}

async fn recorded_start(
    connection: &mut PgConnection,
    shard: u32,
) -> Result<Option<ChainStart>, ArchiveError> {
    let row = sqlx::query("SELECT day, genesis FROM messaging.audit_chain_start WHERE shard = $1")
        .bind(shard_number(shard)?)
        .fetch_optional(connection)
        .await
        .map_err(failed)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let genesis: String = row.try_get("genesis").map_err(failed)?;
    Ok(Some(ChainStart {
        shard,
        day: Day(row.try_get("day").map_err(failed)?),
        genesis: parse_hash(&genesis)?,
    }))
}

async fn acknowledge_in(
    transaction: &mut PgConnection,
    part: &PartAck,
    generation: i64,
) -> Result<(), ArchiveError> {
    let shard = shard_number(part.shard)?;
    leased(transaction, generation).await?;
    let parts: Option<Vec<String>> = sqlx::query_scalar(
        "SELECT parts FROM messaging.audit_finalized_day WHERE shard = $1 AND day = $2",
    )
    .bind(shard)
    .bind(part.day.0)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(failed)?;
    match parts {
        Some(parts) if !parts.contains(&part.name) => {
            let reason = format!("{} is not in the finalized day {}", part.name, part.day);
            return Err(ArchiveError::Refused(reason));
        }
        Some(_) => {}
        None => record_ack(transaction, part, shard, generation).await?,
    }
    sqlx::query(REMOVE)
        .bind(&part.outbox)
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    Ok(())
}

async fn finalize_in(
    transaction: &mut PgConnection,
    day: &FinalizedDay,
) -> Result<(), ArchiveError> {
    let shard = shard_number(day.shard)?;
    leased(transaction, day.generation).await?;
    if let Some(recorded) = recorded(transaction, shard, day).await? {
        if recorded == day.manifest {
            return Ok(());
        }
        return Err(ArchiveError::Differs(format!(
            "the manifest of {}",
            day.day
        )));
    }
    unlisted_ack(transaction, shard, day).await?;
    sqlx::query(
        "INSERT INTO messaging.audit_finalized_day \
         (shard, day, manifest_hash, generation, parts) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(shard)
    .bind(day.day.0)
    .bind(day.manifest.to_string())
    .bind(day.generation)
    .bind(&day.parts)
    .execute(&mut *transaction)
    .await
    .map_err(failed)?;
    sqlx::query("DELETE FROM messaging.audit_acked_part WHERE shard = $1 AND day = $2")
        .bind(shard)
        .bind(day.day.0)
        .execute(&mut *transaction)
        .await
        .map_err(failed)?;
    Ok(())
}

/// The manifest hash recorded for `day`, if it is finalized.
async fn recorded(
    transaction: &mut PgConnection,
    shard: i32,
    day: &FinalizedDay,
) -> Result<Option<Hash>, ArchiveError> {
    let recorded: Option<String> = sqlx::query_scalar(
        "SELECT manifest_hash FROM messaging.audit_finalized_day WHERE shard = $1 AND day = $2",
    )
    .bind(shard)
    .bind(day.day.0)
    .fetch_optional(transaction)
    .await
    .map_err(failed)?;
    recorded.map(|hash| parse_hash(&hash)).transpose()
}

/// Locks the lease row until the transaction ends, and refuses a former generation.
pub(crate) async fn leased(
    transaction: &mut PgConnection,
    generation: i64,
) -> Result<(), ArchiveError> {
    let current: i64 =
        sqlx::query_scalar("SELECT generation FROM messaging.audit_drain_lease FOR UPDATE")
            .fetch_one(transaction)
            .await
            .map_err(failed)?;
    if current != generation {
        return Err(ArchiveError::Fenced {
            held: generation,
            current,
        });
    }
    Ok(())
}

async fn record_ack(
    transaction: &mut PgConnection,
    part: &PartAck,
    shard: i32,
    generation: i64,
) -> Result<(), ArchiveError> {
    sqlx::query(
        "INSERT INTO messaging.audit_acked_part (shard, day, part, generation) \
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(shard)
    .bind(part.day.0)
    .bind(&part.name)
    .bind(generation)
    .execute(transaction)
    .await
    .map_err(failed)?;
    Ok(())
}

/// Refuses a manifest that leaves out a part whose rows were acknowledged.
async fn unlisted_ack(
    transaction: &mut PgConnection,
    shard: i32,
    day: &FinalizedDay,
) -> Result<(), ArchiveError> {
    let unlisted: Option<String> = sqlx::query_scalar(
        "SELECT part FROM messaging.audit_acked_part \
         WHERE shard = $1 AND day = $2 AND NOT (part = ANY($3)) LIMIT 1",
    )
    .bind(shard)
    .bind(day.day.0)
    .bind(&day.parts)
    .fetch_optional(transaction)
    .await
    .map_err(failed)?;
    match unlisted {
        Some(part) => Err(ArchiveError::Refused(format!(
            "the acknowledged part {part} is not in the manifest of {}",
            day.day
        ))),
        None => Ok(()),
    }
}

fn finalized(shard: u32, row: &PgRow) -> Result<FinalizedDay, ArchiveError> {
    let hash: String = row.try_get("manifest_hash").map_err(failed)?;
    Ok(FinalizedDay {
        shard,
        day: Day(row.try_get("day").map_err(failed)?),
        manifest: parse_hash(&hash)?,
        generation: row.try_get("generation").map_err(failed)?,
        parts: row.try_get("parts").map_err(failed)?,
    })
}

fn parse_hash(text: &str) -> Result<Hash, ArchiveError> {
    text.parse()
        .map_err(|_| ArchiveError::Ledger("a recorded manifest hash is not valid".into()))
}

fn shard_number(shard: u32) -> Result<i32, ArchiveError> {
    i32::try_from(shard).map_err(|_| ArchiveError::Ledger(format!("shard {shard} is too large")))
}

pub(crate) fn failed(error: sqlx::Error) -> ArchiveError {
    ArchiveError::Ledger(error.to_string())
}
