//! The metrics of the trail: sizes, quota level and health as gauges in the text format that
//! Prometheus reads, on a listener of its own (`PUSH_AUDIT_METRICS_ADDR`). It is separate from
//! the admin listener: it needs no token and shows no record, only sizes.
//!
//! The same check runs on a timer, so a quota alert in the log does not wait for a scrape.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::Utc;
use tokio_util::sync::CancellationToken;

use crate::quota::{QuotaLevel, QuotaWatch};
use crate::status::{Status, StatusError, StatusSettings, StatusSources, collect};

/// How often the quota is checked without a scrape.
const CHECK_INTERVAL: Duration = Duration::from_secs(600);

/// What a check found.
#[derive(Clone, Debug)]
pub struct Checked {
    pub status: Status,
    /// The level the archive rose to since the last check, if it rose.
    pub crossed: Option<QuotaLevel>,
}

/// Reads the status and watches the quota.
pub struct Watcher {
    pub sources: Arc<dyn StatusSources>,
    pub settings: StatusSettings,
    pub watch: QuotaWatch,
}

impl Watcher {
    pub fn new(sources: Arc<dyn StatusSources>, settings: StatusSettings) -> Watcher {
        Watcher {
            sources,
            settings,
            watch: QuotaWatch::default(),
        }
    }

    /// Collects the status. A rise to a higher quota level is logged as a warning, once.
    pub async fn check(&self) -> Result<Checked, StatusError> {
        let status = collect(self.sources.as_ref(), &self.settings, Utc::now()).await?;
        let crossed = self.watch.observe(status.archive.quota_level);
        if let Some(level) = crossed {
            tracing::warn!(
                level = level.as_str(),
                used_percent = status.archive.used_percent,
                "the audit archive used more of its quota"
            );
        }
        Ok(Checked { status, crossed })
    }
}

fn gauge(page: &mut String, name: &str, help: &str, value: impl std::fmt::Display) {
    let _ = writeln!(
        page,
        "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}"
    );
}

fn labeled(page: &mut String, name: &str, help: &str, store: &str, sizes: &BTreeMap<&str, u64>) {
    let _ = writeln!(page, "# HELP {name} {help}\n# TYPE {name} gauge");
    for (family, bytes) in sizes {
        let _ = writeln!(
            page,
            "{name}{{store=\"{store}\",family=\"{family}\"}} {bytes}"
        );
    }
}

/// The page of gauges for `status`.
pub fn render(status: &Status) -> String {
    let mut page = String::new();
    let archive = &status.archive;
    gauge(
        &mut page,
        "push_audit_quota_level",
        "0 below 80 percent of the quota, 1 from 80, 2 from 95, 3 from 100.",
        archive.quota_level.gauge(),
    );
    gauge(
        &mut page,
        "push_audit_archive_bytes",
        "Bytes the archive takes.",
        archive.bytes,
    );
    gauge(
        &mut page,
        "push_audit_archive_quota_bytes",
        "Bytes the quota allows.",
        archive.quota_bytes,
    );
    gauge(
        &mut page,
        "push_audit_hot_bytes",
        "Bytes the hot store takes.",
        status.hot.bytes,
    );
    gauge(
        &mut page,
        "push_audit_outbox_depth",
        "Records waiting in the outbox.",
        status.sink.outbox_depth,
    );
    gauge(
        &mut page,
        "push_audit_sink_healthy",
        "1 while the sink writer's heartbeat is fresh and no outage is open.",
        u8::from(status.sink.healthy),
    );
    let _ = writeln!(
        page,
        "# HELP push_audit_tier_bytes Bytes of the archive's day objects in an access tier.\n\
         # TYPE push_audit_tier_bytes gauge"
    );
    for (tier, bytes) in &archive.tiers {
        let _ = writeln!(page, "push_audit_tier_bytes{{tier=\"{tier}\"}} {bytes}");
    }
    gauge(
        &mut page,
        "push_audit_tiering_lagging",
        "1 while an object is in a warmer tier than the lifecycle policy says.",
        u8::from(archive.tiering_lagging),
    );
    gauge(
        &mut page,
        "push_audit_expiry_lagging",
        "1 while an object outlives the lifecycle policy's delete rule.",
        u8::from(archive.expiry_lagging),
    );
    let help = "Bytes an event family takes.";
    labeled(
        &mut page,
        "push_audit_family_bytes",
        help,
        "archive",
        &archive.families,
    );
    labeled(
        &mut page,
        "push_audit_family_bytes",
        help,
        "hot",
        &status.hot.families,
    );
    page
}

async fn page(State(watcher): State<Arc<Watcher>>) -> Response {
    match watcher.check().await {
        Ok(checked) => (
            [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
            render(&checked.status),
        )
            .into_response(),
        Err(error) => {
            tracing::warn!(error = %error, "the metrics cannot be read");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// The router of the listener: `/metrics`.
pub fn router(watcher: Arc<Watcher>) -> Router {
    Router::new()
        .route("/metrics", get(page))
        .with_state(watcher)
}

/// Starts the timer that watches the quota, and the listener when `addr` is set. An address
/// in use stops the start.
pub async fn start(
    addr: Option<SocketAddr>,
    watcher: Arc<Watcher>,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    if let Some(addr) = addr {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .context("the metrics listener")?;
        tracing::info!(%addr, "the metrics listener is up");
        let app = router(watcher.clone());
        let stop = shutdown.clone();
        tokio::spawn(async move {
            let served = axum::serve(listener, app).with_graceful_shutdown(stop.cancelled_owned());
            if let Err(error) = served.await {
                tracing::error!(error = %error, "the metrics listener stopped");
            }
        });
    }
    tokio::spawn(watch_quota(watcher, shutdown.clone()));
    Ok(())
}

async fn watch_quota(watcher: Arc<Watcher>, shutdown: CancellationToken) {
    loop {
        if let Err(error) = watcher.check().await {
            tracing::warn!(error = %error, "the quota cannot be checked");
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(CHECK_INTERVAL) => {}
        }
    }
}

#[cfg(test)]
mod tests;
