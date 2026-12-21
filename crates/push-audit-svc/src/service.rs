//! The run loop of push-audit: one drain session after another until shutdown.
//!
//! A session connects, waits for the drainer's lock, reopens the archive and removes the
//! outbox rows that the last staged part already holds. Then it drains batch by batch, and
//! rolls the archive to the next day when the day changes. Any failure ends the session.
//! The records then wait in the outbox, and a new session starts after a pause.

use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use push_audit::record::Timestamp;
use push_credentials::AzureConfig;
use push_store::{Connector, tokens_for};
use sqlx::postgres::PgConnectOptions;
use tokio_util::sync::CancellationToken;

use crate::archive::{Archive, Stores};
use crate::config::{ServiceConfig, Startup, from_lookup};
use crate::drain::Drain;
use crate::sink;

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
    let azure = config.azure.as_ref().map(AzureConfig::source).transpose()?;
    let tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone()).await?;
    let connector = Connector::for_target(&config.database, tokens.as_ref())?;
    drain_until(&connector, &stores, settings, &shutdown).await;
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
            tracing::error!(
                error = format!("{error:#}"),
                "the drain stopped; the outbox keeps the records"
            );
            pause(settings.interval, shutdown).await;
        }
    }
}

async fn session(
    options: &PgConnectOptions,
    stores: &Stores,
    settings: Settings,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let mut drain = Drain::connect(options).await?;
    if !locked(&mut drain, settings.interval, shutdown).await? {
        return Ok(());
    }
    let today = Timestamp(Utc::now()).day();
    let reopened = Archive::open(stores.clone(), settings.shard, today).await?;
    drain.remove(&reopened.chained).await?;
    let mut archive = reopened.archive;
    tracing::info!(day = %archive.day(), "draining the audit outbox");
    while !shutdown.is_cancelled() {
        let now = Timestamp(Utc::now());
        if cycle(&mut drain, &mut archive, settings.batch, now).await? == 0 {
            pause(settings.interval, shutdown).await;
        }
    }
    drain.close().await?;
    Ok(())
}

/// Waits for the drainer's lock. `false` when shutdown came first.
async fn locked(
    drain: &mut Drain,
    interval: Duration,
    shutdown: &CancellationToken,
) -> anyhow::Result<bool> {
    while !drain.try_lock().await? {
        if !pause(interval, shutdown).await {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Sleeps for `interval`. `false` when shutdown came first.
async fn pause(interval: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        () = shutdown.cancelled() => false,
        () = tokio::time::sleep(interval) => true,
    }
}

/// One step at `now`: rolls the archive to `now`'s day, then chains, stages and removes at
/// most `batch` records. Returns how many it moved.
pub async fn cycle(
    drain: &mut Drain,
    archive: &mut Archive,
    batch: u32,
    now: Timestamp,
) -> anyhow::Result<usize> {
    archive.roll(now.day()).await?;
    let queued = drain.ready(batch).await?;
    if queued.is_empty() {
        return Ok(0);
    }
    let ids: Vec<i64> = queued.iter().map(|queued| queued.id).collect();
    archive.append(queued, now).await?;
    drain.remove(&ids).await?;
    Ok(ids.len())
}
