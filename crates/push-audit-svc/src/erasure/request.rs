//! Erasing an account: its data keys are destroyed first, then the destruction is written to
//! the trail as `keys.destroyed`. A destruction whose record could not be queued stays marked
//! unrecorded in the key store, and the next call, or the retention loop, queues it.

use std::sync::Arc;

use chrono::Utc;
use push_audit::Label;
use push_audit::record::Payload;
use push_audit::record::trail::KeysDestroyed;
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{DataKeys, KeyError, Month};
use crate::retention::held_months::HeldMonths;
use crate::sink::TrailStore;
use crate::trail::{Trail, queue};

/// The advisory lock of the writers of `keys.destroyed` records: the bytes of `keysdest`.
const RECORD_LOCK: i64 = 0x6b65_7973_6465_7374;

/// Why an account cannot be erased now.
#[derive(Debug, thiserror::Error)]
pub enum EraseError {
    #[error(transparent)]
    Keys(#[from] KeyError),
    #[error("the record of the destruction cannot be queued: {0}")]
    Queue(String),
    #[error("the legal holds of the archive cannot be read, so no key was destroyed: {0}")]
    Holds(String),
}

/// What an erasure did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Erased {
    pub subject: Uuid,
    /// The months whose keys were destroyed, as `YYYY-MM`.
    pub months: Vec<String>,
    /// The months whose keys stay, because an archive object of the month is under a legal hold.
    pub held_months: Vec<String>,
    /// How many `keys.destroyed` records were queued, which may include earlier erasures.
    pub recorded: usize,
}

/// Destroys data keys and writes the destruction to the trail.
#[derive(Clone)]
pub struct Eraser {
    keys: Arc<dyn DataKeys>,
    trail: Trail,
}

impl Eraser {
    pub fn new(keys: Arc<dyn DataKeys>, trail: Trail) -> Eraser {
        Eraser { keys, trail }
    }

    pub fn keys(&self) -> &dyn DataKeys {
        self.keys.as_ref()
    }

    /// Destroys the keys of `subject` up to `through`, except those of the held months of
    /// `archive`, then queues the records of every
    /// destruction that is not yet in the trail.
    pub async fn erase(
        &self,
        connection: &mut PgConnection,
        archive: &TrailStore,
        (subject, through): (Uuid, Month),
        reason: &Label,
    ) -> Result<Erased, EraseError> {
        let months = self.keys.months(subject, through).await?;
        let held = HeldMonths::new(connection, archive).of(&months).await;
        let held = held.map_err(|error| EraseError::Holds(error.to_string()))?;
        let months = self.keys.destroy(subject, through, &held, reason).await?;
        let recorded = self.record_pending(connection).await?;
        Ok(Erased {
            subject,
            months: months.iter().map(Month::to_string).collect(),
            held_months: held.iter().map(Month::to_string).collect(),
            recorded,
        })
    }

    /// Queues a `keys.destroyed` record for each destruction that is not yet in the trail, and
    /// marks it recorded. Returns how many records it queued. A lock of the messaging database
    /// lets one caller at a time do it, so a request and the retention loop never queue one
    /// destruction twice.
    pub async fn record_pending(&self, connection: &mut PgConnection) -> Result<usize, EraseError> {
        let queue_error = |error: sqlx::Error| EraseError::Queue(error.to_string());
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(RECORD_LOCK)
            .execute(&mut *connection)
            .await
            .map_err(queue_error)?;
        let queued = self.queue_pending(connection).await;
        let freed = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(RECORD_LOCK)
            .execute(&mut *connection)
            .await;
        let count = queued?;
        freed.map_err(queue_error)?;
        Ok(count)
    }

    async fn queue_pending(&self, connection: &mut PgConnection) -> Result<usize, EraseError> {
        let waiting = self.keys.unrecorded().await?;
        let count = waiting.len();
        for destruction in waiting {
            let reason = destruction
                .reason
                .parse()
                .map_err(|_| EraseError::Queue("a destruction has no valid reason".into()))?;
            let payload = Payload::KeysDestroyed(KeysDestroyed {
                subject: destruction.subject,
                months: destruction.months.iter().map(Month::to_string).collect(),
                reason,
            });
            let record = self.trail.record(Utc::now(), payload);
            queue(connection, &record)
                .await
                .map_err(|error| EraseError::Queue(error.to_string()))?;
            self.keys
                .mark_recorded(destruction.subject, &destruction.months)
                .await?;
        }
        Ok(count)
    }
}
