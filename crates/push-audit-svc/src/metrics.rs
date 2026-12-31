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

use crate::forward::Forwarders;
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
    /// The forwarding sinks, whose counters join the page.
    pub forwarders: Forwarders,
}

impl Watcher {
    pub fn new(sources: Arc<dyn StatusSources>, settings: StatusSettings) -> Watcher {
        Watcher {
            sources,
            settings,
            watch: QuotaWatch::default(),
            forwarders: Forwarders::none(),
        }
    }

    /// The watcher that also reports the counters of the forwarding sinks.
    pub fn with_forwarders(self, forwarders: Forwarders) -> Watcher {
        Watcher { forwarders, ..self }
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
    let gauges = plain_gauges(status)
        .into_iter()
        .chain(copy_gauges(status))
        .chain(hold_gauges(status))
        .chain(retention_gauges(status));
    for (name, help, value) in gauges {
        gauge(&mut page, name, help, value);
    }
    let _ = writeln!(
        page,
        "# HELP push_audit_tier_bytes Bytes of the archive's day objects in an access tier.\n\
         # TYPE push_audit_tier_bytes gauge"
    );
    for (tier, bytes) in &status.archive.tiers {
        let _ = writeln!(page, "push_audit_tier_bytes{{tier=\"{tier}\"}} {bytes}");
    }
    let _ = writeln!(
        page,
        "# HELP push_audit_attachment_copy_shadowed_total Copies found with a second version in the archive.\n# TYPE push_audit_attachment_copy_shadowed_total counter\npush_audit_attachment_copy_shadowed_total {}",
        crate::attachments::shadowed_total()
    );
    let help = "Bytes an event family takes.";
    let name = "push_audit_family_bytes";
    labeled(&mut page, name, help, "archive", &status.archive.families);
    labeled(&mut page, name, help, "hot", &status.hot.families);
    page
}

/// The gauges without labels: name, help and value.
fn plain_gauges(status: &Status) -> Vec<(&'static str, &'static str, i64)> {
    let archive = &status.archive;
    let size = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
    vec![
        (
            "push_audit_quota_level",
            "0 below 80 percent of the quota, 1 from 80, 2 from 95, 3 from 100.",
            i64::from(archive.quota_level.gauge()),
        ),
        (
            "push_audit_archive_bytes",
            "Bytes the archive takes.",
            size(archive.bytes),
        ),
        (
            "push_audit_archive_quota_bytes",
            "Bytes the quota allows.",
            size(archive.quota_bytes),
        ),
        (
            "push_audit_hot_bytes",
            "Bytes the hot store takes.",
            size(status.hot.bytes),
        ),
        (
            "push_audit_outbox_depth",
            "Records waiting in the outbox.",
            status.sink.outbox_depth,
        ),
        (
            "push_audit_sink_healthy",
            "1 while the sink writer's heartbeat is fresh and no outage is open.",
            i64::from(status.sink.healthy),
        ),
        (
            "push_audit_tiering_lagging",
            "1 while an object is in a warmer tier than the lifecycle policy says.",
            i64::from(archive.tiering_lagging),
        ),
        (
            "push_audit_expiry_lagging",
            "1 while an object outlives the lifecycle policy's delete rule.",
            i64::from(archive.expiry_lagging),
        ),
    ]
}

/// The gauges of the queue of attachment copies.
fn copy_gauges(status: &Status) -> Vec<(&'static str, &'static str, i64)> {
    let copies = &status.attachment_copies;
    vec![
        (
            "push_audit_attachment_copies_pending",
            "Copies of attachment bytes that wait in the queue.",
            copies.pending,
        ),
        (
            "push_audit_attachment_copy_oldest_age_seconds",
            "How long the oldest queued copy has waited.",
            copies.oldest_age_seconds,
        ),
        (
            "push_audit_attachment_copy_max_attempts",
            "The most attempts any queued copy has had.",
            copies.max_attempts,
        ),
    ]
}

/// The gauges of the legal holds.
fn hold_gauges(status: &Status) -> Vec<(&'static str, &'static str, i64)> {
    let holds = &status.archive.legal_holds;
    vec![
        (
            "push_audit_legal_holds_own",
            "Versions under a legal hold that push-audit set.",
            holds.own,
        ),
        (
            "push_audit_legal_holds_refused",
            "Legal holds of push-audit that the archive refused to clear.",
            holds.refused,
        ),
        (
            "push_audit_legal_holds_not_own",
            "Versions under a legal hold that push-audit did not set.",
            holds.not_own,
        ),
    ]
}

/// The gauges of the hourly retention pass.
fn retention_gauges(status: &Status) -> Vec<(&'static str, &'static str, i64)> {
    let last = &status.retention;
    vec![
        (
            "push_audit_retention_last_complete_timestamp_seconds",
            "When the last retention pass that did all its steps began, or 0 before the first.",
            last.last_complete_at.map_or(0, |at| at.timestamp()),
        ),
        (
            "push_audit_retention_last_failed",
            "1 while the last retention pass failed or left out a step.",
            i64::from(last.last_failed),
        ),
    ]
}

async fn page(State(watcher): State<Arc<Watcher>>) -> Response {
    match watcher.check().await {
        Ok(checked) => (
            [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
            render(&checked.status) + &watcher.forwarders.render(),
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
