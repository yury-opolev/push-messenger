//! The run loop of push-audit: one drain session after another until shutdown.
//!
//! A session connects, waits for the drainer's lock and its lease generation, finds what the
//! last run left, and removes the outbox rows that staged parts already hold. Only then does
//! it finalize and delete staged parts. It drains batch by batch, and rolls the archive to
//! the next day when the day changes. It renews its heartbeat as it goes, and queues the
//! trail's own records: the settings when they change, and the outages of the sink. It moves
//! an outbox row that holds no valid record aside, into the quarantine. Any other failure
//! ends the session. The records then wait in the outbox, and a new session starts
//! after a pause.

use std::time::{Duration, Instant};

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
use crate::config::{ServiceConfig, Startup, from_lookup};
use crate::drain::Drain;
use crate::lock_probe::{self, Backend, Demand, lock_days};
use crate::quarantine::{self, Unreadable};
use crate::sink::{self, TrailStore};
use crate::sink_state::{self, Beat};
use crate::trail::{Trail, Unverified};
use crate::trail_notes;

/// How the drain paces itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The most records chained and staged as one part.
    pub batch: u32,
    /// The pause when the outbox is empty, and after a failure.
    pub interval: Duration,
    /// The chain's shard. Version 1 has one shard.
    pub shard: u32,
    /// How often the heartbeat is renewed.
    pub heartbeat: Duration,
    /// How long one heartbeat holds. message-svc's failClosed refuses sends after it.
    pub healthy_for: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            batch: 500,
            interval: Duration::from_secs(1),
            shard: 0,
            heartbeat: Duration::from_secs(10),
            healthy_for: Duration::from_secs(60),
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
    let locked = sink::open_archive(&config.archive_url, &config.s3)
        .await
        .context("the archive")?;
    let backend = verify_lock(&config, &locked).await?;
    let stores = Stores {
        locked: locked.requiring_lock(lock_days(&config.audit.retention)),
        staging: sink::open(&config.staging_url, &config.s3)
            .await
            .context("staging")?,
        keys: config.key.build(lookup).await?,
    };
    let azure = config.azure.as_ref().map(AzureConfig::source).transpose()?;
    let tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone()).await?;
    let connector = Connector::for_target(&config.database, tokens.as_ref())?;
    let trail = Trail {
        unverified: (backend == Backend::Files).then(|| Unverified {
            backend: backend.name(),
            run: uuid::Uuid::new_v4(),
        }),
        ..Trail::of(&config.audit)
    };
    drain_until(&connector, &stores, &trail, settings, &shutdown).await;
    Ok(())
}

/// Proves the archive's lock, or refuses an archive whose lock this stage cannot verify. A
/// store of local files passes only with the development override, unverified, and the trail
/// then says so.
async fn verify_lock(config: &ServiceConfig, archive: &TrailStore) -> anyhow::Result<Backend> {
    let demand = Demand {
        unlocked_override: !config.probe_lock,
        days: lock_days(&config.audit.retention),
        now: Timestamp(Utc::now()),
    };
    let verified = lock_probe::verify(archive, &config.archive_url, demand).await;
    let (backend, _) = verified.context("the archive's lock")?;
    Ok(backend)
}

/// Runs drain sessions until `shutdown`, with a pause after each failure.
pub async fn drain_until(
    connector: &Connector,
    stores: &Stores,
    trail: &Trail,
    settings: Settings,
    shutdown: &CancellationToken,
) {
    while !shutdown.is_cancelled() {
        let options = connector.options();
        if let Err(error) = session(&options, stores, trail, settings, shutdown).await {
            report(&error);
            pause(settings.interval, shutdown).await;
        }
    }
}

/// Logs why a session ended.
fn report(error: &anyhow::Error) {
    tracing::error!(
        state = "retrying",
        error = format!("{error:#}"),
        "the drain stopped; the outbox keeps the records"
    );
}

async fn session(
    options: &PgConnectOptions,
    stores: &Stores,
    trail: &Trail,
    settings: Settings,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let mut drain = Drain::connect(options).await?;
    let Some(generation) = locked(&mut drain, settings.interval, shutdown).await? else {
        return Ok(());
    };
    sink_state::notice(&mut drain, generation).await?;
    if trail_notes::note_unverified(&mut drain, trail, generation).await? {
        tracing::warn!("the archive is unverified; recorded archive.unverified");
    }
    let mut archive = recover(&mut drain, stores, settings.shard, generation).await?;
    if trail_notes::note_config(&mut drain, trail, generation, Utc::now()).await? {
        tracing::info!(version = %trail.version, "the audit settings changed; recording them");
    }
    tracing::info!(day = %archive.day(), generation, "draining the audit outbox");
    let mut pulse = Pulse {
        trail,
        generation,
        settings,
        last: None,
    };
    while !shutdown.is_cancelled() {
        sink_state::notice(&mut drain, generation).await?;
        let now = Timestamp(Utc::now());
        let behind = now.day() < archive.day();
        let moved = cycle(&mut drain, &mut archive, settings.batch, now).await;
        let moved = quarantined(&mut drain, trail, generation, moved).await?;
        if !behind {
            pulse.tick(&mut drain).await?;
        }
        if moved == 0 {
            pause(settings.interval, shutdown).await;
        }
    }
    drain.close().await?;
    Ok(())
}

/// The outcome of a cycle. A cycle that an unreadable row stopped chained nothing. The row is
/// moved aside, and the cycle counts it as moved, so the next one follows at once.
async fn quarantined(
    drain: &mut Drain,
    trail: &Trail,
    generation: i64,
    moved: anyhow::Result<usize>,
) -> anyhow::Result<usize> {
    let error = match moved {
        Ok(moved) => return Ok(moved),
        Err(error) => error,
    };
    let Some(row) = Unreadable::of(&error) else {
        return Err(error);
    };
    quarantine::move_aside(drain, trail, generation, &row).await?;
    Ok(1)
}

/// Finds what the last run left, removes the outbox rows of the parts it chained, and
/// resumes the archive on today.
async fn recover(
    drain: &mut Drain,
    stores: &Stores,
    shard: u32,
    generation: i64,
) -> anyhow::Result<Archive> {
    let recovery = Recovery::find(stores.clone(), drain, shard, generation).await?;
    for part in recovery.stale() {
        tracing::warn!(part, "a stale staging part is ignored");
    }
    for part in recovery.chained() {
        drain.acknowledge(&part, generation).await?;
    }
    let today = Timestamp(Utc::now()).day();
    Ok(recovery.resume(drain, today).await?)
}

/// The heartbeat of a session, renewed at most once each `settings.heartbeat`.
struct Pulse<'trail> {
    trail: &'trail Trail,
    generation: i64,
    settings: Settings,
    last: Option<Instant>,
}

impl Pulse<'_> {
    /// Renews the heartbeat when it is due, after a cycle that went through. A cycle that
    /// fails ends the session before it, so a stalled drain lets the heartbeat expire.
    async fn tick(&mut self, drain: &mut Drain) -> anyhow::Result<()> {
        if self
            .last
            .is_some_and(|last| last.elapsed() < self.settings.heartbeat)
        {
            return Ok(());
        }
        let beat = Beat {
            generation: self.generation,
            healthy_for: self.settings.healthy_for,
        };
        sink_state::beat(drain, self.trail, beat).await?;
        self.last = Some(Instant::now());
        Ok(())
    }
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
