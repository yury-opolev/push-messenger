//! The admin listener (docs/audit-trail.md, "Admin access"): a second HTTP listener, never in
//! an Ingress, for the operator's status, export and load calls.
//!
//! It is bound once, beside the drain sessions, and so survives a failed session. It runs only
//! when a token or Entra is set.

mod actions;
mod auth;
mod erasure;
mod limiter;
mod loads;
mod request;
mod routes;
mod service;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use push_audit::retention::Policy;
use push_store::Connector;
use tokio_util::sync::CancellationToken;

pub use actions::{ActionError, AdminActions, ExportDone, ExtendedReport, LoadDone, LoadedReport};
pub use auth::{Authenticator, Identity, Refusal};
pub use erasure::{ErasureBody, ErasureInput, validate_erasure};
pub use limiter::FailureLimiter;
pub use loads::Rehydrate;
pub use request::{
    ExportBody, ExportInput, Invalid, LoadBody, LoadInput, MAX_RANGE_DAYS, validate, validate_load,
};
pub use routes::{AdminState, router};
pub use service::TrailAdmin;

use crate::access::PgAccessLog;
use crate::archive::Stores;
use crate::config::ServiceConfig;
use crate::erasure::DataKeys;
use crate::erasure::request::Eraser;
use crate::hot::Hot;
use crate::lock_probe::Backend;
use crate::status::{StatusSettings, StatusSources};
use crate::trail::Trail;

/// Failed sign-ins of one address that are allowed in a window.
const FAILURES_PER_WINDOW: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);

/// What a running push-audit gives the listener.
pub struct Runtime {
    pub connector: Connector,
    pub stores: Stores,
    /// The hot store, or `None` when it is off.
    pub hot: Option<Hot>,
    /// The kind of archive store, as the start probe found it.
    pub backend: Backend,
    /// The data keys, with `erasure: cryptoShred`.
    pub keys: Option<Arc<dyn DataKeys>>,
    /// What the status reads, shared with the metrics.
    pub sources: Arc<dyn StatusSources>,
}

/// Binds the listener and serves it until `shutdown`. Nothing is bound without a token or
/// Entra. A bad Entra setting, or an address in use, stops the start.
pub async fn start(
    config: &ServiceConfig,
    runtime: Runtime,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let Some(admin) = &config.admin else {
        return Ok(());
    };
    let auth = Authenticator::new(admin).map_err(anyhow::Error::msg)?;
    let state = AdminState {
        auth: Arc::new(auth),
        limiter: Arc::new(FailureLimiter::new(FAILURES_PER_WINDOW, FAILURE_WINDOW)),
        actions: Arc::new(trail_admin(config, runtime)),
    };
    let listener = tokio::net::TcpListener::bind(admin.addr)
        .await
        .context("the admin listener")?;
    tracing::info!(addr = %admin.addr, "the admin listener is up");
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let served = axum::serve(listener, app).with_graceful_shutdown(stop.cancelled_owned());
        if let Err(error) = served.await {
            tracing::error!(error = %error, "the admin listener stopped");
        }
    });
    Ok(())
}

fn trail_admin(config: &ServiceConfig, runtime: Runtime) -> TrailAdmin {
    let trail = Trail::of(&config.audit);
    let status = StatusSettings::of(&config.audit, &trail);
    let sources = runtime.sources;
    let hot_enabled = runtime.hot.is_some();
    let hot = runtime.hot.unwrap_or_else(Hot::none);
    TrailAdmin {
        access: Arc::new(PgAccessLog::new(
            runtime.connector.clone(),
            trail.version.clone(),
        )),
        connector: runtime.connector,
        stores: runtime.stores,
        rehydrate: hot_enabled.then(|| Rehydrate::of(&config.audit.hot)),
        hot,
        shard: 0,
        exports: config.audit.exports.clone(),
        forbidden: vec![config.archive_url.clone(), config.staging_url.clone()],
        s3: config.s3.clone(),
        status,
        sources,
        permits: TrailAdmin::permits(),
        eraser: runtime.keys.clone().map(|keys| Eraser::new(keys, trail)),
        keys: runtime.keys,
        retention: Policy::new(&config.audit.retention),
    }
}
