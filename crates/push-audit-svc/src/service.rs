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

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::Utc;
use push_audit::record::Timestamp;
use push_credentials::{AzureConfig, TokenSource};
use push_store::{Connector, tokens_for};
use tokio_util::sync::CancellationToken;

use crate::admin;
use crate::archive::ledger::Ledger;
use crate::archive::recover::Recovery;
use crate::archive::{Archive, Stores};
use crate::attachments::{self, run::CopyLoop};
use crate::config::{HotConfig, ServiceConfig, Startup, from_lookup};
use crate::drain::Drain;
use crate::erasure::request::Eraser;
use crate::erasure::setup::open_keys;
use crate::erasure::{DataKeys, Sealer};
use crate::export;
use crate::hot::Hot;
use crate::hot::keeper::{Keeper, Keeping};
use crate::lock_probe::{self, Backend, Demand, lock_days};
use crate::metrics::{self, Watcher};
use crate::quarantine::{self, Unreadable};
use crate::retention::{self, RetentionLoop};
use crate::sink::{self, TrailStore};
use crate::sink_state::{self, Beat};
use crate::status::StatusSettings;
use crate::status::sources::PgStatusSources;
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
    /// How often the keeper of the hot store runs, besides each day roll.
    pub hot_interval: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            batch: 500,
            interval: Duration::from_secs(1),
            shard: 0,
            heartbeat: Duration::from_secs(10),
            healthy_for: Duration::from_secs(60),
            hot_interval: Duration::from_secs(600),
        }
    }
}

/// What a drain session feeds besides the archive.
#[derive(Clone, Copy)]
pub struct Pipeline<'run> {
    pub trail: &'run Trail,
    /// The keeper of the hot store, if there is one.
    pub keeper: Option<&'run Keeper>,
    /// Seals the payloads of records, with `erasure: cryptoShred`.
    pub sealer: Option<&'run Sealer>,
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
    let stores = open_stores(&config, lookup, locked).await?;
    let azure = config.azure.as_ref().map(AzureConfig::source).transpose()?;
    let tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone()).await?;
    let connector = Connector::for_target(&config.database, tokens.as_ref())?;
    let keeper = keeper(&config.hot, azure.as_ref(), settings, &shutdown).await;
    let keys = open_keys(&config, stores.keys.clone(), azure.as_ref(), &shutdown).await?;
    let sealer = keys.clone().map(Sealer::new);
    let trail = Trail {
        unverified: (backend == Backend::Files).then(|| Unverified {
            backend: backend.name(),
            run: uuid::Uuid::new_v4(),
        }),
        ..Trail::of(&config.audit)
    };
    let shared = Shared {
        config: &config,
        connector: &connector,
        stores: &stores,
        hot: keeper.as_ref().map(|keeper| keeper.hot().clone()),
        backend,
        keys: keys.clone(),
        trail: &trail,
    };
    listen(&shared, &shutdown).await?;
    export::sweep::start(&config.audit.exports.allowed_targets, &shutdown);
    copy_attachments(&shared, lookup, &shutdown).await?;
    let hot = keeper.as_ref().map(|keeper| keeper.hot().maintenance());
    let retention = RetentionLoop::of(
        &config,
        &stores,
        hot,
        keys.map(|keys| Eraser::new(keys, trail.clone())),
    );
    retention::start(retention, connector.clone(), &shutdown);
    let pipeline = Pipeline {
        trail: &trail,
        keeper: keeper.as_ref(),
        sealer: sealer.as_ref(),
    };
    drain_with(&connector, &stores, pipeline, settings, &shutdown).await;
    Ok(())
}

/// What the listeners and the jobs of a run share.
struct Shared<'run> {
    config: &'run ServiceConfig,
    connector: &'run Connector,
    stores: &'run Stores,
    hot: Option<Hot>,
    backend: Backend,
    keys: Option<Arc<dyn DataKeys>>,
    trail: &'run Trail,
}

/// Starts the admin listener and the metrics listener, which read the status from the same
/// sources.
async fn listen(shared: &Shared<'_>, shutdown: &CancellationToken) -> anyhow::Result<()> {
    let Shared {
        config,
        connector,
        stores,
        hot,
        backend,
        keys,
        trail,
    } = shared;
    let sources = Arc::new(PgStatusSources::live(
        connector,
        &stores.locked,
        hot.clone(),
        *backend,
    ));
    let runtime = admin::Runtime {
        connector: (*connector).clone(),
        stores: (*stores).clone(),
        hot: hot.clone(),
        backend: *backend,
        keys: keys.clone(),
        sources: sources.clone(),
    };
    admin::start(config, runtime, shutdown).await?;
    let watcher = Watcher::new(sources, StatusSettings::of(&config.audit, trail));
    metrics::start(config.metrics, Arc::new(watcher), shutdown).await
}

/// Starts the job that copies attachment bytes into the archive, when an attachment store is
/// set. Without one, message-svc has no encrypted objects to copy.
async fn copy_attachments(
    shared: &Shared<'_>,
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let keys = shared.keys.clone();
    let trail = shared.trail.clone();
    match CopyLoop::open(lookup, shared.stores, keys, trail).await? {
        Some(copying) => copying.start(shared.connector.clone(), shutdown),
        None if attachments::run::wanted(&shared.config.audit) => anyhow::bail!(
            "audit.attachments bytes needs PUSH_ATTACHMENT_STORE_* and PUSH_ATTACHMENT_KEY_*: \
             without them push-audit cannot copy the bytes that message-svc queues"
        ),
        None => {}
    }
    Ok(())
}

/// The stores of a run: the locked archive that was opened, staging, and the trail key.
pub(crate) async fn open_stores(
    config: &ServiceConfig,
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    locked: TrailStore,
) -> anyhow::Result<Stores> {
    Ok(Stores {
        locked: locked
            .requiring_lock(lock_days(&config.audit.retention))
            .holding(config.audit.retention.legal_hold),
        staging: sink::open(&config.staging_url, &config.s3)
            .await
            .context("staging")?,
        keys: config.key.build(lookup).await?,
    })
}

/// Builds the hot store, and the keeper that tends it. `None` when the hot store is off, or
/// when its credentials cannot be had: the hot store is only a cache, so the drain must not
/// depend on it. A database that is down opens later, on first use.
async fn keeper(
    config: &HotConfig,
    azure: Option<&Arc<dyn TokenSource>>,
    settings: Settings,
    shutdown: &CancellationToken,
) -> Option<Keeper> {
    let target = config.target.as_ref()?;
    let connector = match tokens_for(target, azure, shutdown.clone())
        .await
        .map_err(anyhow::Error::from)
        .and_then(|tokens| Ok(Connector::for_target(target, tokens.as_ref())?))
    {
        Ok(connector) => connector,
        Err(error) => {
            tracing::warn!(
                hot_behind = true,
                error = format!("{error:#}"),
                "the hot store is off"
            );
            return None;
        }
    };
    let hot = Hot::postgres(&connector, &config.roles);
    Some(Keeper::new(
        hot,
        config.limits,
        settings.hot_interval,
        settings.shard,
    ))
}

/// Proves the archive's lock, or refuses an archive whose lock this stage cannot verify. A
/// store of local files passes only with the development override, unverified, and the trail
/// then says so.
async fn verify_lock(config: &ServiceConfig, archive: &TrailStore) -> anyhow::Result<Backend> {
    let demand = Demand {
        unlocked_override: !config.probe_lock,
        days: lock_days(&config.audit.retention),
        now: Timestamp(Utc::now()),
        legal_hold: config.audit.retention.legal_hold,
    };
    let verified = lock_probe::verify(archive, &config.archive_url, demand).await;
    let (backend, _) = verified.context("the archive's lock")?;
    Ok(backend)
}

/// Runs drain sessions until `shutdown`, with a pause after each failure. It keeps no hot
/// store.
pub async fn drain_until(
    connector: &Connector,
    stores: &Stores,
    trail: &Trail,
    settings: Settings,
    shutdown: &CancellationToken,
) {
    let pipeline = Pipeline {
        trail,
        keeper: None,
        sealer: None,
    };
    drain_with(connector, stores, pipeline, settings, shutdown).await;
}

/// Runs drain sessions that feed `pipeline` until `shutdown`, with a pause after each failure.
pub async fn drain_with(
    connector: &Connector,
    stores: &Stores,
    pipeline: Pipeline<'_>,
    settings: Settings,
    shutdown: &CancellationToken,
) {
    while !shutdown.is_cancelled() {
        if let Err(error) = session(connector, stores, pipeline, settings, shutdown).await {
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
    connector: &Connector,
    stores: &Stores,
    pipeline: Pipeline<'_>,
    settings: Settings,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let trail = pipeline.trail;
    let mut drain = Drain::connect(&connector.options()).await?;
    let Some(generation) = locked(&mut drain, settings.interval, shutdown).await? else {
        return Ok(());
    };
    sink_state::notice(&mut drain, generation).await?;
    if trail_notes::note_unverified(&mut drain, trail, generation).await? {
        tracing::warn!("the archive is unverified; recorded archive.unverified");
    }
    let recovered = recover(&mut drain, stores, settings.shard, generation).await?;
    let (mut archive, keeping) = feeding(pipeline, recovered, connector, stores).await;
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
        let open = archive.day();
        let moved = cycle(&mut drain, &mut archive, settings.batch, now).await;
        if archive.day() != open {
            keeping.as_ref().inspect(|keeping| keeping.wake());
        }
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

/// The archive that also feeds the hot store, and the keeper that tends it. Without a keeper,
/// the archive stays as it is.
async fn feeding(
    pipeline: Pipeline<'_>,
    archive: Archive,
    connector: &Connector,
    stores: &Stores,
) -> (Archive, Option<Keeping>) {
    let archive = match pipeline.sealer {
        Some(sealer) => archive.with_sealer(sealer.clone()),
        None => archive,
    };
    let Some(keeper) = pipeline.keeper else {
        return (archive, None);
    };
    let keeping = keeper.start(connector.clone(), stores.clone()).await;
    (archive.with_hot(keeper.hot().writer()), Some(keeping))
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
