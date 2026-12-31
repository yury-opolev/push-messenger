use async_trait::async_trait;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use push_audit::record::Day;
use serde_json::json;
use tower::ServiceExt;

use super::*;
use crate::archive::family_size::FamilySizes;
use crate::hot::HotDay;
use crate::retention::holds::HoldCounts;
use crate::retention::passes::PassState;
use crate::status::sources::LedgerSpan;
use crate::status::{BridgeStatus, CopyQueue, Families, LockSeen, SinkHealth};

const GIB: u64 = 1 << 30;

/// Sources that report an archive of `bytes`, two families and a hot store.
struct Sized {
    bytes: u64,
    fail: bool,
}

#[async_trait]
impl StatusSources for Sized {
    async fn sink_health(&self) -> Result<SinkHealth, StatusError> {
        Ok(SinkHealth::default())
    }

    async fn outbox_depth(&self) -> Result<i64, StatusError> {
        Ok(3)
    }

    async fn ledger_span(&self, _: i64, _: Day) -> Result<LedgerSpan, StatusError> {
        match self.fail {
            true => Err(StatusError::Read("down".into())),
            false => Ok(LedgerSpan::default()),
        }
    }

    async fn hot_days(&self) -> Result<Option<Vec<HotDay>>, StatusError> {
        Ok(Some(vec![HotDay {
            day: "2026-12-20".parse().unwrap(),
            bytes: 500,
            manifest: None,
            rehydrated_until: None,
        }]))
    }

    async fn archive_bytes(&self) -> Result<u64, StatusError> {
        Ok(self.bytes)
    }

    fn lock(&self) -> Option<LockSeen> {
        None
    }

    async fn bridges(&self) -> Result<BridgeStatus, StatusError> {
        Ok(BridgeStatus::not_tracked())
    }

    async fn copy_queue(&self) -> Result<CopyQueue, StatusError> {
        Ok(CopyQueue {
            pending: 4,
            oldest_queued_at: Some(Utc::now() - chrono::TimeDelta::seconds(90)),
            max_attempts: 7,
        })
    }

    async fn holds(&self) -> Result<HoldCounts, StatusError> {
        Ok(HoldCounts {
            own: 5,
            refused: 1,
            not_own: 2,
        })
    }

    async fn retention(&self) -> Result<PassState, StatusError> {
        Ok(PassState {
            last_complete_at: Some("2026-12-20T00:00:00Z".parse().unwrap()),
            last_failed: true,
        })
    }

    async fn families(&self) -> Result<Families, StatusError> {
        let mut archive = FamilySizes::default();
        archive.add_counted("messages", 300, 3);
        archive.add_counted("edits", 100, 1);
        let mut hot = FamilySizes::default();
        hot.add_counted("messages", 500, 5);
        Ok(Families { archive, hot })
    }
}

fn watcher(bytes: u64, fail: bool) -> Arc<Watcher> {
    Arc::new(Watcher {
        sources: Arc::new(Sized { bytes, fail }),
        settings: StatusSettings {
            config_version: "c0ffee".into(),
            settings: json!({}),
            quota_max_gb: 1,
            hot_max_gb: None,
            hot_window_days: 3,
            lifecycle: Default::default(),
        },
        watch: QuotaWatch::default(),
        forwarders: Forwarders::none(),
    })
}

async fn page_at(percent: u64) -> String {
    let checked = watcher((GIB * percent).div_ceil(100), false)
        .check()
        .await
        .unwrap();
    render(&checked.status)
}

#[tokio::test]
async fn the_quota_level_gauge_follows_79_80_95_and_100_percent() {
    for (percent, level) in [(79, 0), (80, 1), (95, 2), (100, 3)] {
        let page = page_at(percent).await;

        assert!(
            page.contains(&format!("\npush_audit_quota_level {level}\n")),
            "{percent}: {page}"
        );
    }
}

#[tokio::test]
async fn the_page_has_the_sizes_and_the_family_gauges_of_each_store() {
    let page = page_at(80).await;

    assert!(page.contains("push_audit_archive_quota_bytes 1073741824\n"));
    assert!(page.contains("push_audit_hot_bytes 500\n"));
    assert!(page.contains("push_audit_outbox_depth 3\n"));
    assert!(page.contains("push_audit_sink_healthy 0\n"));
    assert!(page.contains("push_audit_tiering_lagging 0\n"));
    assert!(page.contains("push_audit_attachment_copies_pending 4\n"));
    assert!(page.contains("push_audit_attachment_copy_max_attempts 7\n"));
    let age = page.contains("copy_oldest_age_seconds 89\n")
        || page.contains("copy_oldest_age_seconds 90\n");
    assert!(age, "{page}");
    assert!(page.contains("push_audit_expiry_lagging 0\n"));
    assert!(page.contains("push_audit_legal_holds_own 5\n"));
    assert!(page.contains("push_audit_legal_holds_refused 1\n"));
    assert!(page.contains("push_audit_legal_holds_not_own 2\n"));
    assert!(page.contains("push_audit_retention_last_complete_timestamp_seconds 1797724800\n"));
    assert!(page.contains("push_audit_retention_last_failed 1\n"));
    assert!(page.contains("# TYPE push_audit_attachment_copy_shadowed_total counter\n"));
    assert!(page.contains("\npush_audit_attachment_copy_shadowed_total "));
    assert!(page.contains("push_audit_family_bytes{store=\"hot\",family=\"messages\"} 500\n"));
    let share = (GIB * 80).div_ceil(100) * 300 / 400;
    let line =
        format!("push_audit_family_bytes{{store=\"archive\",family=\"messages\"}} {share}\n");
    assert!(page.contains(&line), "{page}");
}

#[tokio::test]
async fn a_crossing_is_reported_by_the_first_check_only() {
    let watcher = watcher((GIB * 85).div_ceil(100), false);

    let first = watcher.check().await.unwrap().crossed;
    let second = watcher.check().await.unwrap().crossed;

    assert_eq!(first, Some(QuotaLevel::Warn80));
    assert_eq!(second, None);
}

#[tokio::test]
async fn the_listener_serves_the_page_and_says_unavailable_when_the_sources_fail() {
    let get = |watcher: Arc<Watcher>| async move {
        let request = Request::get("/metrics").body(Body::empty()).unwrap();
        router(watcher).oneshot(request).await.unwrap()
    };

    let served = get(watcher(GIB, false)).await;
    let failed = get(watcher(GIB, true)).await;

    assert_eq!(served.status(), StatusCode::OK);
    let body = served.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("push_audit_quota_level 3"));
    assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn the_watch_starts_without_a_listener_and_stops_at_shutdown() {
    let shutdown = CancellationToken::new();

    start(None, watcher(0, false), &shutdown).await.unwrap();
    shutdown.cancel();
}

#[tokio::test]
async fn an_address_in_use_stops_the_start() {
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = taken.local_addr().unwrap();

    let started = start(Some(addr), watcher(0, false), &CancellationToken::new()).await;

    assert!(started.is_err());
}

struct Silent;

#[async_trait]
impl crate::forward::Transport for Silent {
    async fn deliver(&self, _: &[Arc<str>]) -> crate::forward::Delivery {
        std::future::pending().await
    }
}

#[tokio::test]
async fn the_page_counts_the_lines_a_forwarding_sink_dropped() {
    let transports: Vec<(String, Arc<dyn crate::forward::Transport>)> =
        vec![("webhook-0".into(), Arc::new(Silent))];
    let forwarders = Forwarders::of(transports);
    let lines: Vec<Arc<str>> = (0..crate::forward::QUEUE_LINES + 2)
        .map(|_| Arc::from("line"))
        .collect();
    forwarders.lanes()[0].offer(&lines);
    let watcher = Arc::try_unwrap(watcher(GIB, false)).ok().unwrap();
    let request = Request::get("/metrics").body(Body::empty()).unwrap();

    let served = router(Arc::new(watcher.with_forwarders(forwarders)))
        .oneshot(request)
        .await
        .unwrap();

    let body = served.into_body().collect().await.unwrap().to_bytes();
    let page = String::from_utf8_lossy(&body);
    assert!(
        page.contains("push_audit_forward_dropped_total{sink=\"webhook-0\"} 2\n"),
        "{page}"
    );
    assert!(
        page.contains("push_audit_forward_queue{sink=\"webhook-0\"}"),
        "{page}"
    );
}
