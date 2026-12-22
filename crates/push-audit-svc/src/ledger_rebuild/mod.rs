//! `push-audit ledger rebuild [--apply]`: adds the finalized days that the archive holds and the
//! ledger lost, for example after the database was restored to an earlier point.
//!
//! It is an operator command, not a route: it needs the drain lock and the trail key. It only
//! adds rows after the ledger's latest day and never deletes a ledger row. Without `--apply` it
//! reads the archive, verifies every day it would add, and says what it would do. With `--apply`
//! it takes the drain lock first, and refuses while another drainer holds it, so stop the
//! service before. Either way it queues an `audit.access` record and logs one `security` line.

pub mod plan;

use anyhow::Context;
use push_audit::record::trail::AccessAction;
use push_audit::{Segment, decode_line};
use push_credentials::AzureConfig;
use push_store::{Connector, tokens_for};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::access::{AccessEntry, AccessError, AccessLog, AdminActor, PgAccessLog, security_line};
use crate::archive::ArchiveError;
use crate::archive::Stores;
use crate::archive::finalize::{manifest_name, official, recorded_manifest};
use crate::archive::ledger::FinalizedDay;
use crate::archive::ledger::Ledger;
use crate::archive::marker::{self, committed};
use crate::archive::objects::read_manifest;
use crate::archive::objects::read_object;
use crate::config::{ServiceConfig, Startup, from_lookup};
use crate::drain::{Drain, DrainError};
use crate::retention::expired;
use crate::service::open_stores;
use crate::sink::{self, TrailStore};
use crate::trail::Trail;
use plan::{Candidate, Plan, RebuildError, Tail, plan_expired};

/// Whether a rebuild changes the ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    DryRun,
    Apply,
}

/// Why a rebuild stopped. Nothing is added after a failure that comes before the first row.
#[derive(Debug, thiserror::Error)]
pub enum RebuildFailure {
    #[error(transparent)]
    Plan(#[from] RebuildError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error(transparent)]
    Drain(#[from] DrainError),
    #[error(transparent)]
    Access(#[from] AccessError),
    #[error("the expired days cannot be read: {0}")]
    Expired(#[from] sqlx::Error),
    #[error("another drainer holds the lock: stop push-audit and run the rebuild again")]
    DrainerRunning,
}

/// What a rebuild found, and whether it did it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub plan: Plan,
    pub applied: bool,
    /// Outbox rows of the added days' records: deleted when applied, else only counted.
    pub outbox_rows: u64,
}

impl Report {
    /// The report as lines for the operator.
    pub fn render(&self) -> String {
        let Some((first, last)) = self.plan.days.first().zip(self.plan.days.last()) else {
            return "The ledger holds every finalized day of the archive. Nothing to do.\n".into();
        };
        let mut lines = Vec::new();
        if let Some(start) = &self.plan.start {
            lines.push(format!(
                "Chain start: {} (genesis {})",
                start.day, start.genesis
            ));
        }
        let (verb, count) = (
            if self.applied { "Added" } else { "Would add" },
            self.plan.days.len(),
        );
        lines.push(format!(
            "{verb} {count} finalized days, {} to {}, all verified against the archive.",
            first.day, last.day
        ));
        if self.outbox_rows > 0 {
            let verb = if self.applied {
                "Deleted"
            } else {
                "Would delete"
            };
            lines.push(format!(
                "{verb} {} outbox rows that hold records of these days already, so they are not drained twice.",
                self.outbox_rows
            ));
        }
        if !self.applied {
            lines.push("This was a dry run. Add --apply to change the ledger.".into());
        }
        lines.join("\n") + "\n"
    }
}

/// A rebuild of one shard's ledger.
pub struct Rebuild<'run> {
    pub stores: &'run Stores,
    pub shard: u32,
    pub access: &'run dyn AccessLog,
    pub actor: AdminActor,
}

/// The operator who runs the command: there is no sign-in on a command line.
pub fn operator() -> AdminActor {
    AdminActor {
        id: Uuid::nil(),
        session: "push-audit-cli".into(),
        client_ip: None,
    }
}

impl Rebuild<'_> {
    /// Plans, verifies and records the rebuild, and applies it in [`Mode::Apply`].
    pub async fn run(&self, drain: &mut Drain, mode: Mode) -> Result<Report, RebuildFailure> {
        let lease = match mode {
            Mode::DryRun => None,
            Mode::Apply => Some(
                drain
                    .try_lock()
                    .await?
                    .ok_or(RebuildFailure::DrainerRunning)?,
            ),
        };
        let found = candidates(&self.stores.locked, self.shard).await?;
        let markers = committed(&self.stores.locked, self.shard).await?;
        let tail = tail(drain, self.shard).await?;
        let expired = expired::all(&mut drain.connection, self.shard).await?;
        let plan = plan_expired(&found, &markers, &tail, self.shard, &expired)?;
        for day in &plan.days {
            official(self.stores, day).await?;
        }
        self.record(mode, &plan).await?;
        let outbox_rows = match lease {
            Some(lease) => self.add(drain, &plan, lease).await?,
            None => self.duplicates(drain, &plan).await?,
        };
        Ok(Report {
            plan,
            applied: lease.is_some(),
            outbox_rows,
        })
    }

    async fn record(&self, mode: Mode, plan: &Plan) -> Result<(), RebuildFailure> {
        let entry = AccessEntry {
            actor: self.actor.clone(),
            action: AccessAction::RebuildLedger,
            filter: None,
            records: None,
            target: Some(format!("{mode:?}, {} days", plan.days.len())),
            export_id: None,
        };
        self.access.record(&entry).await?;
        security_line(&entry);
        Ok(())
    }

    /// Adds the chain start and the days, and the commit marker of each day that has none.
    /// Returns how many outbox rows of the days' records it deleted.
    async fn add(&self, drain: &mut Drain, plan: &Plan, lease: i64) -> Result<u64, RebuildFailure> {
        if let Some(start) = plan.start {
            drain.start_chain(start, lease).await?;
        }
        let mut removed = 0;
        for day in &plan.days {
            let archived = archived_ids(self.stores, day).await?;
            removed += drain.restore_day(day, lease, &archived).await?;
            marker::write(&self.stores.locked, day).await?;
        }
        Ok(removed)
    }

    /// How many outbox rows hold a record of the days that a rebuild would add.
    async fn duplicates(&self, drain: &mut Drain, plan: &Plan) -> Result<u64, RebuildFailure> {
        let mut rows = 0;
        for day in &plan.days {
            let archived = archived_ids(self.stores, day).await?;
            rows += drain.archived_in_outbox(&archived).await?;
        }
        Ok(rows)
    }
}

/// The ids of the records that the archive holds for `day`, read from its verified objects.
async fn archived_ids(stores: &Stores, day: &FinalizedDay) -> Result<Vec<Uuid>, ArchiveError> {
    let manifest = recorded_manifest(stores, day).await?;
    let segment = Segment {
        day: day.day,
        shard: day.shard,
    };
    let mut ids = Vec::new();
    for listed in &manifest.objects {
        let object = read_object(stores, segment, &listed.name).await?;
        for line in object.text.lines() {
            let chained =
                decode_line(line).map_err(|error| ArchiveError::Invalid(error.to_string()))?;
            ids.push(chained.record.id);
        }
    }
    Ok(ids)
}

async fn tail(ledger: &mut dyn Ledger, shard: u32) -> Result<Tail, ArchiveError> {
    let latest = ledger.latest_day(shard).await?;
    Ok(Tail {
        chain_start: ledger.chain_start(shard).await?,
        latest: latest.map(|latest| (latest.day, latest.manifest)),
    })
}

/// Every manifest in the archive for `shard`, whichever drainer wrote it.
async fn candidates(locked: &TrailStore, shard: u32) -> Result<Vec<Candidate>, ArchiveError> {
    let mut found = Vec::new();
    for name in locked.list(&format!("manifests/{shard}")).await? {
        let generation = generation_of(&name)
            .ok_or_else(|| ArchiveError::Invalid(format!("{name} is not a manifest name")))?;
        let manifest = read_manifest(locked, &name)
            .await?
            .ok_or_else(|| ArchiveError::Missing(name.clone()))?;
        let segment = Segment {
            day: manifest.day,
            shard: manifest.shard,
        };
        if manifest_name(segment, generation) != name {
            return Err(ArchiveError::Invalid(format!("{name} names another day")));
        }
        found.push(Candidate::new(generation, manifest));
    }
    Ok(found)
}

/// The generation in `manifests/<shard>/<day>/<generation>.json`.
fn generation_of(name: &str) -> Option<i64> {
    let file = name.rsplit('/').next()?;
    file.strip_suffix(".json")?.parse().ok()
}

/// Reads the arguments after `ledger`: `rebuild` and the optional `--apply`.
pub fn parse(args: &[String]) -> Result<Mode, String> {
    match args {
        [name] if name == "rebuild" => Ok(Mode::DryRun),
        [name, flag] if name == "rebuild" && flag == "--apply" => Ok(Mode::Apply),
        _ => Err("usage: push-audit ledger rebuild [--apply]".into()),
    }
}

/// `push-audit ledger rebuild`: reads the settings, opens the archive and the database, and
/// runs the rebuild. Returns the report for the operator.
pub async fn command(
    args: &[String],
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
) -> anyhow::Result<String> {
    let mode = parse(args).map_err(anyhow::Error::msg)?;
    let Startup::Run(config) = from_lookup(lookup)? else {
        anyhow::bail!("audit is off: there is no ledger to rebuild");
    };
    push_credentials::install_crypto_provider();
    let locked = sink::open_archive(&config.archive_url, &config.s3)
        .await
        .context("the archive")?;
    let stores = open_stores(&config, lookup, locked).await?;
    let shutdown = CancellationToken::new();
    let connector = connector(&config, &shutdown).await?;
    let access = PgAccessLog::new(connector.clone(), Trail::of(&config.audit).version);
    let rebuild = Rebuild {
        stores: &stores,
        shard: 0,
        access: &access,
        actor: operator(),
    };
    let mut drain = Drain::connect(&connector.options()).await?;
    let report = rebuild.run(&mut drain, mode).await;
    drain.close().await?;
    shutdown.cancel();
    Ok(report?.render())
}

async fn connector(
    config: &ServiceConfig,
    shutdown: &CancellationToken,
) -> anyhow::Result<Connector> {
    let azure = config.azure.as_ref().map(AzureConfig::source).transpose()?;
    let tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone()).await?;
    Ok(Connector::for_target(&config.database, tokens.as_ref())?)
}

#[cfg(test)]
mod tests;
