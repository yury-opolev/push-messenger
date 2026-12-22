//! Running the service: the HTTP API, the health endpoints and graceful shutdown.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use push_credentials::startup::{redis_permanent, retry};
use push_credentials::{AuthMode, AzureConfig, RedisConnector, SecretReloader};
use push_store::{Connector, grant_runtime_access, is_permanent_startup, tokens_for};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

mod overrides;

use overrides::check_overrides;

use crate::admin::{AdminApi, admin_router};
use crate::agent_key::AgentKeySignIn;
use crate::api::{Api, router};
use crate::calls::{CallLog, GrpcCalls, NoCalls};
use crate::config::{Config, MigrateConfig};
use crate::db::{MIGRATOR, grant_worker_access_on};
use crate::directory::{Directory, GrpcDirectory, NoDirectory, message_svc_with_bearer};
use crate::entra::{EntraAppSignIn, EntraSignIn};
use crate::identity::{Admission, Authenticator};
use crate::limits::{Limits, RedisCounter};
use crate::links::LinkSigner;
use crate::oidc::OidcSignIn;
use crate::owners::{AgentOwnerApi, GrpcAgentOwners, NoAgentOwners};
use crate::password::Passwords;
use crate::secrets::Secrets;
use crate::service::{Auth, Settings, SignIn};
use crate::startup::{Health, health_router, log_sign_in_mode};
use crate::templates::{GrpcTemplates, NoTemplates, TemplateRegistry};
use crate::tokens::AccessTokens;
use crate::turn::Turn;

/// The APIs auth-svc asks message-svc.
type MessageSvcApis = (
    Arc<dyn Directory>,
    Arc<dyn TemplateRegistry>,
    Arc<dyn CallLog>,
    Arc<dyn AgentOwnerApi>,
);

/// How long to wait before trying an unreachable dependency again.
const RETRY_DELAY: Duration = Duration::from_secs(2);
/// Longest wait for a password-hash slot before a request is refused as `unavailable`.
const HASH_WAIT: Duration = Duration::from_secs(2);
/// How often an Entra ID-only service signs out password devices created since.
const PASSWORD_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// What a binary of one's own substitutes (spec 2026-10-19 pluggable identity, D6): an
/// authenticator, served at `/v1/auth/{its provider id}` when `PUSH_AUTH_PROVIDERS` names
/// `external`, and an admission asked on every sign-in by token (Entra ID's and the OpenID
/// providers' included).
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub authenticator: Option<Arc<dyn Authenticator>>,
    pub admission: Option<Arc<dyn Admission>>,
}

/// Runs the service with the built-in sign-in until `shutdown` is cancelled:
/// [`serve_with`] and no overrides.
pub async fn serve(
    config: Config,
    http: TcpListener,
    health: TcpListener,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    serve_with(config, http, health, shutdown, Overrides::default()).await
}

/// Runs the service until `shutdown` is cancelled, then finishes the requests in
/// progress and closes the database pool. `overrides` must agree with
/// `PUSH_AUTH_PROVIDERS` (spec D7): anything else stops start-up at once, before a
/// datastore is contacted.
///
/// The health endpoints answer at once: `/healthz` always, `/readyz` only once the
/// database is migrated and answers a ping, and never after shutdown began. Postgres and
/// Redis are retried until they answer, so the service may start before them.
pub async fn serve_with(
    config: Config,
    http: TcpListener,
    health: TcpListener,
    shutdown: CancellationToken,
    overrides: Overrides,
) -> anyhow::Result<()> {
    check_overrides(&config.providers, &config.oidc, &overrides).map_err(anyhow::Error::msg)?;
    // Every secret is read through its handle when used, so a reloaded file takes effect
    // at once; with reload off the handles never change.
    let reloader = SecretReloader::new(config.reload.clone());
    let secrets = Secrets::watch(&config, &reloader).map_err(crate::config::problem)?;
    let tokens = AccessTokens::clone(&secrets.tokens.current());
    let links = LinkSigner::clone(&secrets.links.current());
    let (directory, templates, call_history, agent_owners): MessageSvcApis =
        match (&config.message_svc_url, &secrets.directory) {
            (Some(url), Some(bearer)) => {
                // One channel for every API: they are served on the same listener.
                let channel =
                    message_svc_with_bearer(url, bearer.clone()).map_err(anyhow::Error::msg)?;
                (
                    Arc::new(GrpcDirectory::over(channel.clone())),
                    Arc::new(GrpcTemplates::over(channel.clone())),
                    Arc::new(GrpcCalls::over(channel.clone())),
                    Arc::new(GrpcAgentOwners::over(channel)),
                )
            }
            _ => {
                tracing::warn!(
                    "PUSH_MESSAGE_SVC_URL is not set: GET /v1/users, the template routes and \
                     the call history answer 503, since only message-svc knows whose profiles \
                     a user may see and keeps the templates and calls"
                );
                (
                    Arc::new(NoDirectory),
                    Arc::new(NoTemplates),
                    Arc::new(NoCalls),
                    Arc::new(NoAgentOwners),
                )
            }
        };
    let turn = Turn::new(config.turn.clone()).map_err(anyhow::Error::msg)?;
    let turn = Arc::new(match secrets.turn.clone() {
        Some(secret) => turn.with_shared_secret(secret),
        None => turn,
    });
    match turn.mode() {
        Some(mode) => tracing::info!(
            mode,
            "voice call relays: GET /v1/calls/ice-servers is served"
        ),
        None => tracing::info!(
            "PUSH_TURN_MODE is not set: GET /v1/calls/ice-servers answers turn_unavailable"
        ),
    }
    let reload_task = reloader.spawn(shutdown.clone());
    if let Some(interval) = reloader.interval() {
        tracing::info!(
            interval_seconds = interval.as_secs(),
            "the application secrets are reloaded from their files"
        );
    }
    let ready = Health {
        pool: Arc::new(OnceLock::new()),
        shutdown: shutdown.clone(),
        turn: Arc::clone(&turn),
        reloader: reloader.clone(),
    };
    let health_server = tokio::spawn(
        axum::serve(health, health_router(ready.clone()))
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .into_future(),
    );

    push_credentials::install_crypto_provider();
    // Built before the datastores, so a bad sign-in setting stops start-up at once.
    let TokenSignIns {
        entra,
        entra_app,
        oidc,
    } = token_sign_ins(&config).map_err(anyhow::Error::msg)?;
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
    let Some(pool) = retry(
        "postgres",
        RETRY_DELAY,
        &shutdown,
        &postgres_fatal,
        || async {
            if config.run_migrations {
                // Migrations run on a dedicated connection, not on the request pool, whose
                // statement and lock timeouts are sized for requests.
                connector.migrate(&MIGRATOR, &["citext"]).await?;
                if let Some(role) = &config.worker_role {
                    let owner = connector.single().await?;
                    let granted = grant_worker_access_on(&owner, role).await;
                    owner.close().await;
                    granted?;
                }
            }
            anyhow::Ok(connector.pool(&config.store).await?)
        },
    )
    .await?
    else {
        return finish(health_server).await;
    };
    let Some(counter) = retry("redis", RETRY_DELAY, &shutdown, &redis_fatal, || async {
        anyhow::Ok(RedisCounter::with_connector(&redis, shutdown.clone()).await?)
    })
    .await?
    else {
        pool.close().await;
        return finish(health_server).await;
    };

    log_sign_in_mode(&config.providers, !config.oidc.is_empty());
    let auth = Auth::new(
        pool.clone(),
        Settings {
            public_url: config.public_url.clone(),
            passwords: Passwords::owasp(),
            links,
            tokens,
            hash_concurrency: config.hash_concurrency,
            hash_queue: config.hash_queue,
            hash_wait: HASH_WAIT,
        },
    )
    .with_agents_per_user(config.agents_per_user)
    .with_join_policy(config.join_policy)
    .with_reloadable_tokens(secrets.tokens.clone())
    .with_reloadable_links(secrets.links.clone())
    .with_sign_in(SignIn {
        password: config.providers.password,
        entra,
    })
    .with_oidc(oidc);
    let auth = match entra_app {
        Some(app) => auth.with_entra_app(app),
        None => auth,
    };
    let auth = match &config.agent_key {
        Some(settings) => auth.with_agent_key(
            AgentKeySignIn::new(settings.clone(), pool.clone()).map_err(anyhow::Error::msg)?,
        ),
        None => auth,
    };
    let auth = match overrides.authenticator {
        Some(authenticator) => auth.with_external(authenticator),
        None => auth,
    };
    let auth = match overrides.admission {
        Some(admission) => auth.with_admission(admission),
        None => auth,
    };
    for authenticator in auth.authenticators() {
        // Keys are fetched now so the first sign-in is quick; a failure only warns:
        // readiness never depends on an identity provider (spec 2026-10-19 D4).
        tokio::spawn(async move { authenticator.warm().await });
    }
    let sweeper = if config.providers.password {
        None
    } else {
        // Entra ID only: every password session ends now, before this replica is ready
        // (spec D16). Idempotent; replicas share the work.
        let revoked = auth
            .revoke_password_devices(&shutdown)
            .await
            .context("sign out the password devices")?;
        tracing::info!(
            target: "security",
            event = "auth.password_sessions.revoked",
            devices = revoked,
            "email and password sign-in is off: password devices were signed out"
        );
        if shutdown.is_cancelled() {
            pool.close().await;
            return finish(health_server).await;
        }
        // Replicas of the previous version (password still on) may sign password devices
        // in during a rolling update: they are signed out again periodically.
        Some(password_sweeper(
            auth.clone(),
            PASSWORD_SWEEP_INTERVAL,
            shutdown.clone(),
        ))
    };
    let _ = ready.pool.set(pool.clone());
    let limits = Limits::new(Arc::new(counter));
    let api = router(Api {
        auth: auth.clone(),
        limits: limits.clone(),
        client_ip_header: config.client_ip_header.clone(),
        directory,
        templates: Arc::clone(&templates),
        call_history,
        agent_owners,
        turn,
    });
    // The admin listener exists only with its token (spec D15).
    let admin_server = match &config.admin_token {
        Some(token) => {
            let listener = TcpListener::bind(config.admin_addr)
                .await
                .with_context(|| format!("bind the admin listener {}", config.admin_addr))?;
            tracing::info!(addr = %config.admin_addr, "serving the admin API");
            let mut admin_api = AdminApi::new(auth.clone(), limits.clone(), token);
            if let Some(secondary) = &config.admin_token_secondary {
                admin_api = admin_api.with_secondary_token(secondary);
            }
            if let Some(tokens) = &secrets.admin {
                admin_api = admin_api.with_reloadable_tokens(tokens.clone());
            }
            let admin = admin_router(admin_api.with_templates(templates));
            Some(tokio::spawn(
                axum::serve(
                    listener,
                    admin.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(shutdown.clone().cancelled_owned())
                .into_future(),
            ))
        }
        None => None,
    };
    tracing::info!(addr = %config.http_addr, "serving HTTP");
    let result = axum::serve(
        http,
        api.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
    .await;
    if let Some(sweeper) = sweeper {
        let _ = sweeper.await;
    }
    pool.close().await;
    if let Some(admin_server) = admin_server {
        admin_server.await??;
    }
    if let Some(reload_task) = reload_task {
        let _ = reload_task.await;
    }
    tracing::info!("stopped");
    result?;
    finish(health_server).await
}

/// The sign-ins by token that are built from the configuration alone.
struct TokenSignIns {
    /// Only when `entra` is offered.
    entra: Option<EntraSignIn>,
    entra_app: Option<EntraAppSignIn>,
    oidc: Vec<OidcSignIn>,
}

/// Builds [`TokenSignIns`], and checks the settings of `agent-key`, whose authenticator
/// needs the database.
fn token_sign_ins(config: &Config) -> Result<TokenSignIns, String> {
    let entra = config.entra.clone().map(EntraSignIn::new).transpose()?;
    let entra_app = match (&entra, &config.entra_app) {
        (Some(verifier), Some(settings)) => Some(verifier.app(settings.clone())?),
        _ => None,
    };
    if let Some(settings) = &config.agent_key {
        crate::agent_key::check(settings)?;
    }
    let oidc = config.oidc.iter().cloned().map(OidcSignIn::new);
    Ok(TokenSignIns {
        entra: entra.filter(|_| config.providers.entra),
        entra_app,
        oidc: oidc.collect::<Result<_, _>>()?,
    })
}

/// `push-auth migrate`: applies the `auth` migrations (checking that `citext` is
/// allow-listed), grants `PUSH_DATABASE_RUNTIME_ROLE` the use of the `auth` schema and
/// `PUSH_AUTH_WORKER_ROLE` the worker's narrow access, then returns.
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
    connector.migrate(&MIGRATOR, &["citext"]).await?;
    let pool = connector.single().await?;
    let granted = async {
        if let Some(role) = &config.runtime_role {
            grant_runtime_access(&pool, "auth", role).await?;
        }
        if let Some(role) = &config.worker_role {
            grant_worker_access_on(&pool, role).await?;
        }
        anyhow::Ok(())
    }
    .await;
    pool.close().await;
    granted?;
    shutdown.cancel();
    tracing::info!("push_auth is migrated");
    Ok(())
}

/// Waits for the health server to stop.
async fn finish(health_server: tokio::task::JoinHandle<std::io::Result<()>>) -> anyhow::Result<()> {
    health_server.await??;
    Ok(())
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

/// While password sign-in is off, signs out every `every` the password devices that
/// appeared since the last sweep (an older replica's sign-in during a rolling update),
/// until `shutdown`. Failures are logged and tried again at the next round.
pub(crate) fn password_sweeper(
    auth: Auth,
    every: Duration,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(every) => {}
            }
            match auth.revoke_password_devices(&shutdown).await {
                Ok(0) => {}
                Ok(revoked) => tracing::info!(
                    target: "security",
                    event = "auth.password_sessions.revoked",
                    devices = revoked,
                    "password devices created since the last sweep were signed out"
                ),
                Err(error) => {
                    tracing::warn!(%error, "signing out password devices failed; trying again");
                }
            }
        }
    })
}
