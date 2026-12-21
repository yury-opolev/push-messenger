//! The run loop of push-audit: one drain session after another until shutdown.
//!
//! A session connects, waits for the drainer's lock and its lease generation, finds what the
//! last run left, and removes the outbox rows that staged parts already hold. Only then does
//! it finalize and delete staged parts. It drains batch by batch, and rolls the archive to
//! the next day when the day changes. Any failure ends the session.
//! The records then wait in the outbox, and a new session starts after a pause.

use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use push_audit::record::Timestamp;
use push_credentials::AzureConfig;
use push_store::{Connector, tokens_for};
use sqlx::postgres::PgConnectOptions;
use tokio_util::sync::CancellationToken;

use crate::archive::ledger::Ledger;
use crate::archive::recover::Recovery;
use crate::archive::{Archive, Stores};
use crate::config::{ServiceConfig, Startup, UNLOCKED_ARCHIVE, from_lookup};
use crate::drain::{Drain, DrainError};
use crate::lock_probe;
use crate::sink::{self, TrailStore};

/// How the drain paces itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The most records chained and staged as one part.
    pub batch: u32,
    /// The pause when the outbox is empty, and after a failure.
    pub interval: Duration,
    /// The chain's shard. Version 1 has one shard.
    pub shard: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            batch: 500,
            interval: Duration::from_secs(1),
            shard: 0,
        }
    }
}

/// Reads the settings through `lookup` and drains until `shutdown`. With audit off and no
/// primary sink it returns at once: it connects to nothing and reads nothing else.
pub async fn run(
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    match from_lookup(lookup)? {
        Startup::Off => {
            tracing::info!("audit is off and keeps no archive; push-audit has nothing to do");
            Ok(())
        }
        Startup::Run(config) => serve(*config, lookup, Settings::default(), shutdown).await,
    }
}

/// Opens the stores, the trail key and the database, then drains until `shutdown`.
pub async fn serve(
    config: ServiceConfig,
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    settings: Settings,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    push_credentials::install_crypto_provider();
    let stores = Stores {
        locked: sink::open(&config.archive_url)
            .await
            .context("the archive")?,
        staging: sink::open(&config.staging_url).await.context("staging")?,
        keys: config.key.build(lookup).await?,
    };
    check_lock(config.probe_lock, &stores.locked).await?;
    let azure = config.azure.as_ref().map(AzureConfig::source).transpose()?;
    let tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone()).await?;
    let connector = Connector::for_target(&config.database, tokens.as_ref())?;
    drain_until(&connector, &stores, settings, &shutdown).await;
    Ok(())
}

/// Proves the archive's lock, unless the development override skips the probe.
async fn check_lock(probe_lock: bool, archive: &TrailStore) -> anyhow::Result<()> {
    if !probe_lock {
        tracing::warn!(
            "{UNLOCKED_ARCHIVE}=1 skips the lock probe, so nothing proves that the archive \
             refuses changes; use it for development only"
        );
        return Ok(());
    }
    let probe = lock_probe::probe(archive, Timestamp(Utc::now()))
        .await
        .context("the archive's lock")?;
    tracing::info!(
        probe,
        "the archive refused to change or delete the lock probe"
    );
    Ok(())
}

/// Runs drain sessions until `shutdown`, with a pause after each failure.
pub async fn drain_until(
    connector: &Connector,
    stores: &Stores,
    settings: Settings,
    shutdown: &CancellationToken,
) {
    while !shutdown.is_cancelled() {
        if let Err(error) = session(&connector.options(), stores, settings, shutdown).await {
            report(&error);
            pause(settings.interval, shutdown).await;
        }
    }
}

/// Logs why a session ended. An unreadable outbox row stalls the drain until an operator
/// removes it, so it is logged with the state `stalled` and the row's id.
fn report(error: &anyhow::Error) {
    if let Some(DrainError::Unreadable { id, .. }) = error.downcast_ref::<DrainError>() {
        tracing::error!(
            state = "stalled",
            row = id,
            error = format!("{error:#}"),
            "the drain is stalled on an unreadable outbox row; later records wait behind it"
        );
        return;
    }
    tracing::error!(
        state = "retrying",
        error = format!("{error:#}"),
        "the drain stopped; the outbox keeps the records"
    );
}

async fn session(
    options: &PgConnectOptions,
    stores: &Stores,
    settings: Settings,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let mut drain = Drain::connect(options).await?;
    let Some(generation) = locked(&mut drain, settings.interval, shutdown).await? else {
        return Ok(());
    };
    let recovery = Recovery::find(stores.clone(), &mut drain, settings.shard, generation).await?;
    for part in recovery.stale() {
        tracing::warn!(part, "a stale staging part is ignored");
    }
    for part in recovery.chained() {
        drain.acknowledge(&part, generation).await?;
    }
    let today = Timestamp(Utc::now()).day();
    let mut archive = recovery.resume(&mut drain, today).await?;
    tracing::info!(day = %archive.day(), generation, "draining the audit outbox");
    while !shutdown.is_cancelled() {
        let now = Timestamp(Utc::now());
        if cycle(&mut drain, &mut archive, settings.batch, now).await? == 0 {
            pause(settings.interval, shutdown).await;
        }
    }
    drain.close().await?;
    Ok(())
}

/// Waits for the drainer's lock and returns the new lease generation. `None` when shutdown
/// came first.
async fn locked(
    drain: &mut Drain,
    interval: Duration,
    shutdown: &CancellationToken,
) -> anyhow::Result<Option<i64>> {
    loop {
        if let Some(generation) = drain.try_lock().await? {
            return Ok(Some(generation));
        }
        if !pause(interval, shutdown).await {
            return Ok(None);
        }
    }
}

/// Sleeps for `interval`. `false` when shutdown came first.
async fn pause(interval: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        () = shutdown.cancelled() => false,
        () = tokio::time::sleep(interval) => true,
    }
}

/// One step at `now`: rolls the archive to `now`'s day, then chains, stages and acknowledges
/// at most `batch` records. Returns how many it moved. A clock behind the open day moves
/// nothing, so the next step tries again.
pub async fn cycle(
    drain: &mut Drain,
    archive: &mut Archive,
    batch: u32,
    now: Timestamp,
) -> anyhow::Result<usize> {
    if now.day() < archive.day() {
        tracing::warn!(now = %now, open = %archive.day(), "the clock is behind the open day");
        return Ok(0);
    }
    archive.roll(drain, now.day()).await?;
    let queued = drain.ready(batch).await?;
    let Some(part) = archive.append(queued, now).await? else {
        return Ok(0);
    };
    drain.acknowledge(&part, archive.generation()).await?;
    Ok(part.outbox.len())
}
