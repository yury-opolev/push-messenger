//! Running the service: the gRPC API, the health endpoints and graceful shutdown.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use push_credentials::startup::{redis_permanent, retry};
use push_credentials::{
    AuthMode, AzureConfig, RedisConnector, Rejected, ReloadableSecret, SecretReloader,
};
use push_domain::{DomainError, Messaging, Quota, SystemClock};
use push_proto::internal::v1::accounts_server::AccountsServer;
use push_proto::internal::v1::agent_owners_server::AgentOwnersServer;
use push_proto::internal::v1::attachments_server::AttachmentsServer;
use push_proto::internal::v1::calls_server::CallsServer;
use push_proto::internal::v1::directory_server::DirectoryServer;
use push_proto::internal::v1::messaging_server::MessagingServer;
use push_proto::internal::v1::templates_server::TemplatesServer;
use push_store::{Connector, PgStore, grant_runtime_access, is_permanent_startup, tokens_for};
use tokio::task::JoinSet;
use tokio_stream::wrappers::TcpListenerStream;
use tokio_util::sync::CancellationToken;

use crate::Listeners;
use crate::attachments::{AttachmentSettings, AttachmentsApi, LinkKeys, run_garbage_collection};
use crate::calls::{CallHistory, CallHistoryApi, CallService, CallsApi, RedisCalls};
use crate::config::{AttachmentsConfig, Config, MigrateConfig, token_pair};
use crate::grpc::{AccountsApi, DirectoryApi, InternalToken, InternalTokens, MessagingApi};
use crate::metrics::Metrics;
use crate::notify::RedisNotifier;
use crate::owners::{AgentOwnersApi, run_refusal_sweeper};
use crate::templates::{TemplatesApi, seed_builtins, seeding_is_permanent};

/// How long to wait before trying an unreachable dependency again.
const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Runs the service until `shutdown` is cancelled, then finishes the calls in progress
/// and closes the database pool. All `listeners` must be bound already.
///
/// The health endpoints answer at once: `/healthz` always, `/readyz` only once the
/// database is migrated and answers a ping, Redis has connected and the built-in templates
/// are seeded, and never after shutdown began. Postgres, Redis and seeding are retried
/// until they succeed, so the service may start before its datastores. `/metrics` serves
/// the call history metrics, the call metrics with calls enabled and the secret reload
/// metrics with `PUSH_SECRET_RELOAD`, in the Prometheus text format. The internal tokens
/// are reread from their files with `PUSH_SECRET_RELOAD` until shutdown, and so is the
/// attachment link key. The call history
/// retention purge and the attachment garbage collection run beside the APIs until
/// shutdown, and with calls enabled the call sweeper too. `Attachments` is served on the
/// `Messaging` listener behind the same token.
pub async fn serve(
    config: Config,
    listeners: Listeners,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let Listeners {
        messaging: grpc,
        accounts,
        directory,
        health,
    } = listeners;
    // Each API checks the tokens of its handle at every call, so a reloaded file takes
    // effect at once; with reload off the handles never change.
    let reloader = SecretReloader::new(config.reload.clone());
    let [accounts_tokens, directory_tokens, messaging_tokens] = watch_internal_tokens(
        &reloader,
        [
            [
                ("PUSH_ACCOUNTS_TOKEN", config.accounts_token.as_deref()),
                (
                    "PUSH_ACCOUNTS_TOKEN_SECONDARY",
                    config.accounts_token_secondary.as_deref(),
                ),
            ],
            [
                ("PUSH_DIRECTORY_TOKEN", config.directory_token.as_deref()),
                (
                    "PUSH_DIRECTORY_TOKEN_SECONDARY",
                    config.directory_token_secondary.as_deref(),
                ),
            ],
            [
                ("PUSH_MESSAGING_TOKEN", config.messaging_token.as_deref()),
                (
                    "PUSH_MESSAGING_TOKEN_SECONDARY",
                    config.messaging_token_secondary.as_deref(),
                ),
            ],
        ],
    )?;
    let attachments = attachment_settings(&reloader, &config.attachments)?;
    let ready = Health {
        store: Arc::new(OnceLock::new()),
        shutdown: shutdown.clone(),
        metrics: Arc::new(Metrics::new()),
        calls: config.calls.enabled.then(|| Arc::new(OnceLock::new())),
        reloader: reloader.clone(),
    };
    let health_server = tokio::spawn(
        axum::serve(health, health_router(ready.clone()))
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .into_future(),
    );
    let reload_task = reloader.spawn(shutdown.clone());
    if let Some(interval) = reloader.interval() {
        tracing::info!(
            interval_seconds = interval.as_secs(),
            "the internal tokens are reloaded from their files"
        );
    }

    if config.accounts_token.is_none() {
        tracing::warn!(
            "PUSH_ACCOUNTS_TOKEN is not set: the Accounts API refuses every call, so the \
             worker cannot relay users and devices"
        );
    }
    if config.messaging_token.is_none() {
        tracing::warn!(
            "PUSH_MESSAGING_TOKEN is not set: the Messaging API refuses every call, so the \
             gateway cannot serve clients"
        );
    }
    if config.directory_token.is_none() {
        tracing::warn!(
            "PUSH_DIRECTORY_TOKEN is not set: the Directory API refuses every call, so \
             auth-svc cannot show profiles"
        );
    }
    push_credentials::install_crypto_provider();
    let azure = config
        .azure
        .as_ref()
        .map(AzureConfig::source)
        .transpose()
        .context("the Azure identity")?;
    let pg_tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone())
        .await
        .context("PostgreSQL credentials")?;
    let connector = Connector::for_target(&config.database, pg_tokens.as_ref())?;
    let redis = RedisConnector::open(&config.redis, azure.as_ref(), shutdown.clone())
        .await
        .context("Redis credentials")?;
    // Per datastore: a refused token or certificate is configuration in Entra mode only,
    // so a password-mode datastore keeps retrying exactly as before.
    let pg_entra = config.database.mode() == AuthMode::AzureEntra;
    let postgres_fatal = move |error: &anyhow::Error| pg_entra && is_permanent_startup(error);
    let redis_entra = config.redis.mode() == AuthMode::AzureEntra;
    let redis_fatal = move |error: &anyhow::Error| redis_entra && redis_permanent(error);
    let Some(store) = retry(
        "postgres",
        RETRY_DELAY,
        &shutdown,
        &postgres_fatal,
        || async {
            // Services migrate on a connection of their own, not on the pool: a migration must
            // not inherit the pool's request-sized statement and lock timeouts.
            if config.run_migrations {
                connector.migrate(&push_store::MIGRATOR, &[]).await?;
            }
            anyhow::Ok(PgStore::new(connector.pool(&config.store).await?))
        },
    )
    .await?
    else {
        return finish(health_server).await;
    };
    let Some(notifier) = retry("redis", RETRY_DELAY, &shutdown, &redis_fatal, || async {
        anyhow::Ok(RedisNotifier::with_connector(&redis).await?)
    })
    .await?
    else {
        store.close().await;
        return finish(health_server).await;
    };
    let presence = Arc::new(notifier.presence());
    let attachment_bytes = config.attachments.bytes.build(store.clone()).await?;
    let call_notifier = notifier.clone();
    let messaging = Arc::new(
        Messaging::new(store.clone(), SystemClock, notifier)
            .with_refusal_delay(
                delta(config.agents.refusal_min),
                delta(config.agents.refusal_max),
            )
            .with_attachments(attachments.is_some()),
    );
    // Before readiness and serving, so clients find the built-ins in the first catalog.
    let seeding_fatal = |error: &anyhow::Error| {
        error
            .downcast_ref::<DomainError>()
            .is_some_and(seeding_is_permanent)
    };
    let seeded = retry("templates", RETRY_DELAY, &shutdown, &seeding_fatal, || {
        let messaging = Arc::clone(&messaging);
        async move { anyhow::Ok(seed_builtins(&messaging).await?) }
    })
    .await;
    match seeded {
        Ok(Some(_)) => {}
        Ok(None) => {
            store.close().await;
            return finish(health_server).await;
        }
        Err(error) => {
            store.close().await;
            return Err(error);
        }
    }
    let _ = ready.store.set(store.clone());
    let history = Arc::new(CallHistory::new(
        Arc::clone(&messaging),
        call_notifier.clone(),
        Arc::clone(&ready.metrics),
    ));
    let calls = ready.calls.as_ref().map(|redis| {
        let _ = redis.set(call_notifier.calls());
        tracing::info!(
            ring_s = config.calls.ring.as_secs(),
            grace_s = config.calls.grace.as_secs(),
            "calls are enabled"
        );
        Arc::new(CallService::new(
            Arc::clone(&messaging),
            call_notifier.calls(),
            call_notifier.clone(),
            config.calls.timing(),
            Arc::clone(&ready.metrics),
        ))
    });
    let mut messaging_api = MessagingApi::with_presence(Arc::clone(&messaging), presence);
    if let Some(calls) = &calls {
        messaging_api = messaging_api.with_calls(Arc::clone(calls) as Arc<dyn CallsApi>);
    }
    if let Some(attachments) = &attachments {
        tracing::info!(
            max_bytes = attachments.max_bytes,
            link_ttl_s = attachments.link_ttl.num_seconds(),
            "attachments are enabled"
        );
        messaging_api = messaging_api.with_attachments(attachments.clone());
    }
    let mut owners_api = AgentOwnersApi::new(Arc::clone(&messaging));
    if let Some(settings) = &attachments {
        owners_api = owners_api.with_attachments(settings.clone());
    }
    let attachments_api = AttachmentsApi::new(Arc::clone(&messaging), attachments)
        .with_bytes(attachment_bytes.clone());

    // Every socket is already listening, so connections wait in the backlog until
    // the corresponding tonic server starts accepting.
    let mut servers = JoinSet::new();
    {
        let bytes = attachment_bytes;
        let shutdown = shutdown.clone();
        let store = store.clone();
        servers.spawn(async move {
            let mut last_repair = tokio::time::Instant::now() - Duration::from_secs(86400);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
                if bytes.drain(&store, chrono::Utc::now()).await.is_err() {
                    tracing::warn!(
                        class = "metadata_unavailable",
                        "attachment deletion drain deferred"
                    );
                }
                if last_repair.elapsed() >= Duration::from_secs(86400) {
                    if bytes.repair(&store, chrono::Utc::now()).await.is_err() {
                        tracing::warn!(class = "store_unavailable", "attachment repair deferred");
                    }
                    last_repair = tokio::time::Instant::now();
                }
            }
            Ok::<(), tonic::transport::Error>(())
        });
    }
    tracing::info!(addr = %config.grpc_addr, "serving Messaging and Attachments gRPC");
    // The gateway's token guards both: each trusts the user and device ids it is given.
    let messaging_token = with_tokens(
        InternalToken::messaging(config.messaging_token)
            .with_secondary(config.messaging_token_secondary),
        messaging_tokens,
    );
    servers.spawn(
        tonic::transport::Server::builder()
            .add_service(MessagingServer::with_interceptor(
                messaging_api,
                messaging_token.clone(),
            ))
            .add_service(AttachmentsServer::with_interceptor(
                attachments_api,
                messaging_token,
            ))
            .serve_with_incoming_shutdown(
                TcpListenerStream::new(grpc),
                shutdown.clone().cancelled_owned(),
            ),
    );
    tracing::info!(addr = %config.accounts_grpc_addr, "serving Accounts gRPC");
    servers.spawn(
        tonic::transport::Server::builder()
            .add_service(AccountsServer::with_interceptor(
                AccountsApi::new(Arc::clone(&messaging)),
                with_tokens(
                    InternalToken::accounts(config.accounts_token)
                        .with_secondary(config.accounts_token_secondary),
                    accounts_tokens,
                ),
            ))
            .serve_with_incoming_shutdown(
                TcpListenerStream::new(accounts),
                shutdown.clone().cancelled_owned(),
            ),
    );
    tracing::info!(addr = %config.directory_grpc_addr, "serving Directory, Templates, Calls and AgentOwners gRPC");
    let directory_token = with_tokens(
        InternalToken::directory(config.directory_token)
            .with_secondary(config.directory_token_secondary),
        directory_tokens,
    );
    servers.spawn(
        tonic::transport::Server::builder()
            .add_service(DirectoryServer::with_interceptor(
                DirectoryApi::new(Arc::clone(&messaging)),
                directory_token.clone(),
            ))
            .add_service(TemplatesServer::with_interceptor(
                TemplatesApi::new(Arc::clone(&messaging)),
                directory_token.clone(),
            ))
            .add_service(AgentOwnersServer::with_interceptor(
                owners_api,
                directory_token.clone(),
            ))
            .add_service(CallsServer::with_interceptor(
                CallHistoryApi::new(Arc::clone(&history)),
                directory_token,
            ))
            .serve_with_incoming_shutdown(
                TcpListenerStream::new(directory),
                shutdown.clone().cancelled_owned(),
            ),
    );
    {
        let shutdown = shutdown.clone();
        let days = config.calls.history_days;
        servers.spawn(async move {
            history.run_retention(days, shutdown).await;
            Ok(())
        });
    }
    {
        let shutdown = shutdown.clone();
        let messaging = Arc::clone(&messaging);
        servers.spawn(async move {
            run_garbage_collection(messaging, shutdown).await;
            Ok(())
        });
    }
    {
        let shutdown = shutdown.clone();
        let every = config.agents.sweep;
        servers.spawn(async move {
            run_refusal_sweeper(messaging, every, shutdown).await;
            Ok(())
        });
    }
    if let Some(calls) = calls {
        let shutdown = shutdown.clone();
        servers.spawn(async move {
            calls.run_sweeper(shutdown).await;
            Ok(())
        });
    }
    let result = supervise(servers, &shutdown).await;
    store.close().await;
    if let Some(reload_task) = reload_task {
        let _ = reload_task.await;
    }
    let health_result = finish(health_server).await;
    tracing::info!("stopped");
    if let Err(error) = &health_result {
        tracing::error!(error = %format!("{error:#}"), "health server failed");
    }
    result?;
    health_result
}

/// A configured duration as a domain time span.
fn delta(duration: Duration) -> chrono::TimeDelta {
    chrono::TimeDelta::from_std(duration).unwrap_or(chrono::TimeDelta::MAX)
}

/// The attachment settings when attachments are enabled, their link keys registered with
/// `reloader` so a rotated key file applies from the next link on.
fn attachment_settings(
    reloader: &SecretReloader,
    config: &AttachmentsConfig,
) -> anyhow::Result<Option<AttachmentSettings>> {
    let (true, Some(key)) = (config.enabled, config.link_key.as_deref()) else {
        return Ok(None);
    };
    let keys = reloader
        .watch(
            ("PUSH_ATTACHMENT_LINK_KEY", key),
            config
                .link_key_secondary
                .as_deref()
                .map(|secondary| ("PUSH_ATTACHMENT_LINK_KEY_SECONDARY", secondary)),
            LinkKeys::build,
        )
        .map_err(crate::config::problem)?;
    Ok(Some(AttachmentSettings {
        keys,
        max_bytes: config.max_bytes,
        max_pixels: config.max_pixels,
        quota: Quota {
            uploads_per_hour: config.uploads_per_hour,
            bytes_per_day: config.bytes_per_day,
        },
        link_ttl: delta(config.link_ttl),
        max_concurrent_decodes: config.max_concurrent_decodes,
        max_concurrent_uploads: config.max_concurrent_uploads,
    }))
}

/// One internal API's token variables, primary then secondary, with their start-up values.
type ApiTokens<'a> = [(&'static str, Option<&'a str>); 2];

/// The current tokens of one internal API.
type Tokens = ReloadableSecret<InternalTokens>;

/// The tokens of each internal API registered with `reloader`, which follow their files
/// when reload is on; none for an API without a token (it stays off). As at start-up,
/// every token is used for one API only: a reloaded value another API currently accepts
/// (its primary or secondary) is refused, keeping the previous pair.
fn watch_internal_tokens<const N: usize>(
    reloader: &SecretReloader,
    apis: [ApiTokens<'_>; N],
) -> anyhow::Result<[Option<Tokens>; N]> {
    // Filled once every API is watched, so each `build` sees the others' current tokens.
    let registry: Arc<OnceLock<Vec<(usize, Tokens)>>> = Arc::default();
    let mut handles: [Option<Tokens>; N] = std::array::from_fn(|_| None);
    for (index, [(primary, primary_value), (secondary, secondary_value)]) in
        apis.into_iter().enumerate()
    {
        let Some(primary_value) = primary_value else {
            continue;
        };
        let registry = Arc::clone(&registry);
        let elsewhere = move |value: &str| {
            registry.get().is_some_and(|apis| {
                apis.iter()
                    .any(|(api, tokens)| *api != index && tokens.current().accept(value))
            })
        };
        let tokens = reloader
            .watch(
                (primary, primary_value),
                secondary_value.map(|value| (secondary, value)),
                move |primary, secondary| {
                    token_pair(primary, secondary).map_err(|(rejected, _)| rejected)?;
                    if elsewhere(primary) {
                        return Err(Rejected::Primary);
                    }
                    if secondary.is_some_and(&elsewhere) {
                        return Err(Rejected::Secondary);
                    }
                    Ok(InternalTokens::new(primary, secondary))
                },
            )
            .map_err(crate::config::problem)?;
        handles[index] = Some(tokens);
    }
    let _ = registry.set(
        handles
            .iter()
            .enumerate()
            .filter_map(|(index, tokens)| tokens.clone().map(|tokens| (index, tokens)))
            .collect(),
    );
    Ok(handles)
}

/// `guard` checking the current value of `tokens`, when the API has any.
fn with_tokens(
    guard: InternalToken,
    tokens: Option<ReloadableSecret<InternalTokens>>,
) -> InternalToken {
    match tokens {
        Some(tokens) => guard.with_tokens(tokens),
        None => guard,
    }
}

/// Cancels and drains every API before the caller releases shared resources.
async fn supervise<E>(
    mut servers: JoinSet<Result<(), E>>,
    shutdown: &CancellationToken,
) -> anyhow::Result<()>
where
    E: std::error::Error + Send + Sync + 'static,
{
    let first = servers.join_next().await;
    let coordinated = shutdown.is_cancelled();
    shutdown.cancel();
    let mut result = match first {
        Some(outcome) => outcome
            .context("gRPC server task failed")
            .and_then(|outcome| outcome.context("gRPC server failed")),
        None => anyhow::bail!("no gRPC servers to supervise"),
    };
    if result.is_ok() && !coordinated {
        result = Err(anyhow::anyhow!("gRPC server stopped before shutdown"));
    }
    while let Some(outcome) = servers.join_next().await {
        let sibling = outcome
            .context("gRPC server task failed")
            .and_then(|outcome| outcome.context("gRPC server failed"));
        if let Err(error) = sibling {
            tracing::error!(error = %format!("{error:#}"), "gRPC sibling failed during shutdown");
            if result.is_ok() {
                result = Err(error);
            }
        }
    }
    result
}

/// `push-message-svc migrate`: applies the migrations of `push_messaging` and, with
/// `PUSH_DATABASE_RUNTIME_ROLE`, grants that role the use of the `messaging` schema, then
/// returns. For a migration job whose identity owns the database while the service runs
/// as another (`PUSH_RUN_MIGRATIONS=false`).
pub async fn migrate(config: MigrateConfig) -> anyhow::Result<()> {
    push_credentials::install_crypto_provider();
    let shutdown = CancellationToken::new();
    let azure = config
        .azure
        .as_ref()
        .map(AzureConfig::source)
        .transpose()
        .context("the Azure identity")?;
    let tokens = tokens_for(&config.database, azure.as_ref(), shutdown.clone())
        .await
        .context("PostgreSQL credentials")?;
    let connector = Connector::for_target(&config.database, tokens.as_ref())?;
    connector.migrate(&push_store::MIGRATOR, &[]).await?;
    if let Some(role) = &config.runtime_role {
        let pool = connector.single().await?;
        let granted = grant_runtime_access(&pool, "messaging", role).await;
        pool.close().await;
        granted?;
    }
    shutdown.cancel();
    tracing::info!("push_messaging is migrated");
    Ok(())
}

/// Waits for the health server to stop.
async fn finish(health_server: tokio::task::JoinHandle<std::io::Result<()>>) -> anyhow::Result<()> {
    health_server.await??;
    Ok(())
}

#[derive(Clone)]
struct Health {
    store: Arc<OnceLock<PgStore>>,
    shutdown: CancellationToken,
    /// The call and call history metrics.
    metrics: Arc<Metrics>,
    /// With calls enabled: the call store once Redis connected.
    calls: Option<Arc<OnceLock<RedisCalls>>>,
    /// The secret reload counters, with `PUSH_SECRET_RELOAD`.
    reloader: SecretReloader,
}

fn health_router(health: Health) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics))
        .with_state(health)
}

/// Prometheus text: the call history families, the call families with calls enabled
/// (`push_calls_live` while Redis answers) and the secret reload families with
/// `PUSH_SECRET_RELOAD`.
async fn metrics(State(health): State<Health>) -> impl IntoResponse {
    let mut body = health.metrics.render_history();
    if let Some(redis) = &health.calls {
        let live = match redis.get() {
            Some(redis) => match redis.live_count().await {
                Ok(live) => Some(live),
                Err(error) => {
                    tracing::debug!(%error, "push_calls_live could not be read");
                    None
                }
            },
            None => None,
        };
        body.push_str(&health.metrics.render(live));
    }
    body.push_str(&health.reloader.render_metrics());
    body.push_str(&crate::attachment_bytes::render_metrics());
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
}

async fn readyz(State(health): State<Health>) -> (StatusCode, &'static str) {
    if health.shutdown.is_cancelled() {
        return (StatusCode::SERVICE_UNAVAILABLE, "shutting down");
    }
    match health.store.get() {
        None => (StatusCode::SERVICE_UNAVAILABLE, "starting"),
        Some(store) => match store.ping().await {
            Ok(()) if !health.shutdown.is_cancelled() => (StatusCode::OK, "ready"),
            Ok(()) => (StatusCode::SERVICE_UNAVAILABLE, "shutting down"),
            Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "database unreachable"),
        },
    }
}

/// Structured JSON logs on stdout. The level comes from `RUST_LOG` (default `info`).
pub fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_current_span(false)
        .init();
}

/// Resolves on Ctrl-C, or on SIGTERM where there is one (Kubernetes sends it).
pub async fn terminated() {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn an_unexpected_api_exit_cancels_and_drains_all_siblings() {
        for failure in ["success", "error", "panic"] {
            let shutdown = CancellationToken::new();
            let drained = Arc::new(AtomicUsize::new(0));
            let mut servers = JoinSet::new();
            servers.spawn(async move {
                match failure {
                    "success" => Ok(()),
                    "error" => Err(std::io::Error::other("API transport failure")),
                    _ => panic!("API task panic"),
                }
            });
            for _ in 0..2 {
                let shutdown = shutdown.clone();
                let drained = Arc::clone(&drained);
                servers.spawn(async move {
                    shutdown.cancelled().await;
                    tokio::task::yield_now().await;
                    drained.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                });
            }

            let error = tokio::time::timeout(Duration::from_secs(1), supervise(servers, &shutdown))
                .await
                .expect("supervision cancels siblings promptly")
                .unwrap_err();
            let expected = match failure {
                "success" => "stopped before shutdown",
                "error" => "API transport failure",
                _ => "API task panic",
            };
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert!(shutdown.is_cancelled());
            assert_eq!(drained.load(Ordering::SeqCst), 2);
        }
    }

    #[test]
    fn a_reload_never_gives_one_api_another_apis_token() {
        let token = |letter: &str| letter.repeat(32);
        let directory = std::path::PathBuf::from("target")
            .join(format!("message-cross-reload-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = |name: &str| directory.join(name);
        let write = |name: &str, letter: &str| std::fs::write(file(name), token(letter)).unwrap();
        write("accounts", "a");
        write("accounts-secondary", "b");
        write("messaging", "m");
        let reloader = SecretReloader::new(Some(push_credentials::ReloadSettings {
            interval: Duration::from_secs(30),
            files: [
                ("PUSH_ACCOUNTS_TOKEN", file("accounts")),
                ("PUSH_ACCOUNTS_TOKEN_SECONDARY", file("accounts-secondary")),
                ("PUSH_MESSAGING_TOKEN", file("messaging")),
            ]
            .into_iter()
            .collect(),
        }));
        let [accounts, directory_api, messaging] = watch_internal_tokens(
            &reloader,
            [
                [
                    ("PUSH_ACCOUNTS_TOKEN", Some(token("a").as_str())),
                    ("PUSH_ACCOUNTS_TOKEN_SECONDARY", Some(token("b").as_str())),
                ],
                [
                    ("PUSH_DIRECTORY_TOKEN", None),
                    ("PUSH_DIRECTORY_TOKEN_SECONDARY", None),
                ],
                [
                    ("PUSH_MESSAGING_TOKEN", Some(token("m").as_str())),
                    ("PUSH_MESSAGING_TOKEN_SECONDARY", None),
                ],
            ],
        )
        .unwrap();
        assert!(directory_api.is_none());
        let (accounts, messaging) = (accounts.unwrap(), messaging.unwrap());
        let accepts = |tokens: &ReloadableSecret<InternalTokens>, letters: &str| {
            letters
                .chars()
                .map(|letter| tokens.current().accept(&token(&letter.to_string())))
                .collect::<Vec<_>>()
        };
        let invalid = |name: &str| {
            format!("push_secret_reload_total{{secret=\"{name}\",result=\"invalid\"}} ")
        };
        let count = |metrics: &str, prefix: &str| {
            metrics
                .lines()
                .find_map(|line| line.strip_prefix(prefix))
                .unwrap()
                .to_owned()
        };

        // Accounts' primary, then its secondary, may not become Messaging's token.
        write("accounts", "m");
        reloader.poll();
        let after_primary = (accepts(&accounts, "abm"), reloader.render_metrics());
        write("accounts", "a");
        write("accounts-secondary", "m");
        reloader.poll();
        let after_secondary = (accepts(&accounts, "abm"), reloader.render_metrics());
        // A valid rotation still applies; Messaging may not take Accounts' new standby.
        write("accounts", "b");
        write("accounts-secondary", "c");
        write("messaging", "c");
        reloader.poll();
        let rotated = (
            accepts(&accounts, "abc"),
            accepts(&messaging, "mc"),
            reloader.render_metrics(),
        );
        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(after_primary.0, [true, true, false]);
        assert_eq!(
            count(&after_primary.1, &invalid("PUSH_ACCOUNTS_TOKEN")),
            "1"
        );
        assert_eq!(after_secondary.0, [true, true, false]);
        assert_eq!(
            count(
                &after_secondary.1,
                &invalid("PUSH_ACCOUNTS_TOKEN_SECONDARY")
            ),
            "1"
        );
        assert_eq!(rotated.0, [false, true, true]);
        assert_eq!(rotated.1, [true, false]);
        assert_eq!(count(&rotated.2, &invalid("PUSH_MESSAGING_TOKEN")), "1");
    }

    #[tokio::test]
    async fn coordinated_shutdown_preserves_sibling_errors() {
        for fails in [false, true] {
            let shutdown = CancellationToken::new();
            let mut servers = JoinSet::new();
            servers.spawn(async { Ok::<(), std::io::Error>(()) });
            servers.spawn(async move {
                tokio::task::yield_now().await;
                if fails {
                    Err(std::io::Error::other("failure while draining"))
                } else {
                    Ok(())
                }
            });
            shutdown.cancel();
            let result = supervise(servers, &shutdown).await;
            if fails {
                let error = result.unwrap_err();
                assert!(format!("{error:#}").contains("failure while draining"));
            } else {
                result.unwrap();
            }
        }
    }
}
