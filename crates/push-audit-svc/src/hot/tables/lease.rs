//! The lock of a day, as a lease on its entity. The lock holder writes its own name and an end
//! time with the version it read, so only one taker wins. A task renews the lease while the
//! guard lives. Every change that needs the lock names the entity's version, which a new
//! holder has changed: a loader that lost its lease fails at its next change.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use push_audit::record::Day;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::TableHot;
use super::layout::{DAYS_PARTITION, day_key, day_table};
use super::state::{DayRow, LEASE_UNTIL, OWNER, change, stamp};
use super::store::{Operation, Outcome, TableError, TableStore};
use crate::hot::{DayLock, HotError};

/// How long a lease holds without a renewal.
const LEASE_FOR: Duration = Duration::from_secs(60);

/// How often the holder renews.
pub(super) const RENEW_EVERY: Duration = Duration::from_secs(20);

/// The leases this process holds, by day.
pub(super) type Held = Arc<Mutex<HashMap<Day, Arc<Lease>>>>;

/// A lease on one day.
pub(super) struct Lease {
    store: Arc<dyn TableStore>,
    day: Day,
    owner: String,
    /// The version of the day entity that the next change must match.
    etag: tokio::sync::Mutex<String>,
}

impl Lease {
    /// Runs the operations `build` gives for the day entity's version, as one transaction
    /// whose first step changes the day entity. When another change got in between, the
    /// lease is read again once: it still counts when it is still ours.
    pub(super) async fn change(
        &self,
        build: impl Fn(&str) -> Vec<Operation>,
    ) -> Result<(), HotError> {
        let mut etag = self.etag.lock().await;
        for attempt in 0..2 {
            let steps = build(&etag);
            let outcome = self
                .store
                .transact(day_table(), DAYS_PARTITION, &steps)
                .await?;
            match outcome {
                Outcome::Done(versions) => {
                    let version = versions.into_iter().next().flatten();
                    *etag = version.ok_or_else(|| TableError::Malformed("no version".into()))?;
                    return Ok(());
                }
                Outcome::PreconditionFailed if attempt == 0 => *etag = self.adopt().await?,
                _ => break,
            }
        }
        Err(HotError::NotLocked(self.day))
    }

    /// The version of the day entity, when the lease on it is still ours.
    async fn adopt(&self) -> Result<String, HotError> {
        let key = day_key(self.day);
        let entity = self.store.get(day_table(), DAYS_PARTITION, &key).await?;
        let ours = entity
            .as_ref()
            .and_then(DayRow::parse)
            .filter(|row| row.owner.as_deref() == Some(self.owner.as_str()));
        ours.map(|row| row.etag)
            .ok_or(HotError::NotLocked(self.day))
    }

    async fn renew(&self) -> Result<(), HotError> {
        let until = stamp(Utc::now() + LEASE_FOR);
        self.change(|etag| {
            let entity = change(self.day).with(LEASE_UNTIL, until.clone());
            vec![Operation::merge(entity, etag)]
        })
        .await
    }

    async fn release(&self) -> Result<(), HotError> {
        self.change(|etag| {
            let entity = change(self.day).with(OWNER, "").with(LEASE_UNTIL, "");
            vec![Operation::merge(entity, etag)]
        })
        .await
    }
}

/// Renews the lease until the task is aborted or the lease is lost.
async fn keep(lease: Arc<Lease>, every: Duration) {
    loop {
        tokio::time::sleep(every).await;
        match lease.renew().await {
            Err(HotError::NotLocked(day)) => {
                tracing::warn!(%day, "the lease of a hot day was lost");
                return;
            }
            Err(error) => tracing::warn!(%error, "the lease of a hot day was not renewed"),
            Ok(()) => {}
        }
    }
}

/// The guard of a lease. Dropping it stops the renewals and gives the lease up.
pub(super) struct TableLease {
    lease: Arc<Lease>,
    held: Held,
    renewer: JoinHandle<()>,
}

impl Drop for TableLease {
    fn drop(&mut self) {
        self.renewer.abort();
        let mut held = self.held.lock().unwrap();
        if held
            .get(&self.lease.day)
            .is_some_and(|lease| Arc::ptr_eq(lease, &self.lease))
        {
            held.remove(&self.lease.day);
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let lease = self.lease.clone();
            runtime.spawn(async move {
                if let Err(error) = lease.release().await {
                    tracing::debug!(%error, "the lease of a hot day was not released");
                }
            });
        }
    }
}

impl TableHot {
    /// Takes the lease of `day`, or `None` when another holder has it.
    pub(super) async fn lock_day(&self, day: Day) -> Result<Option<DayLock>, HotError> {
        let row = self.ensure_day(day).await?;
        let now = Utc::now();
        if row.leased(now) {
            return Ok(None);
        }
        let owner = Uuid::new_v4().to_string();
        let entity = change(day)
            .with(OWNER, owner.as_str())
            .with(LEASE_UNTIL, stamp(now + LEASE_FOR));
        let step = Operation::merge(entity, &row.etag);
        let outcome = self
            .store
            .transact(day_table(), DAYS_PARTITION, &[step])
            .await?;
        let Outcome::Done(versions) = outcome else {
            return Ok(None);
        };
        let etag = versions.into_iter().next().flatten();
        let etag = etag.ok_or_else(|| TableError::Malformed("no version".into()))?;
        let lease = Arc::new(Lease {
            store: self.store.clone(),
            day,
            owner,
            etag: tokio::sync::Mutex::new(etag),
        });
        self.held.lock().unwrap().insert(day, lease.clone());
        let renewer = tokio::spawn(keep(lease.clone(), self.renew_every));
        let guard = TableLease {
            lease,
            held: self.held.clone(),
            renewer,
        };
        Ok(Some(DayLock::held(guard)))
    }

    /// The lease this process holds on `day`.
    pub(super) fn lease_of(&self, day: Day) -> Result<Arc<Lease>, HotError> {
        let held = self.held.lock().unwrap();
        held.get(&day).cloned().ok_or(HotError::NotLocked(day))
    }
}
