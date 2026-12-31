use chrono::TimeDelta;
use serde_json::json;

use super::*;
use crate::archive::family_size::FamilySizes;
use crate::hot::HotDay;
use crate::sink::bucket::{ObjectVersion, Tier};

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn now() -> DateTime<Utc> {
    "2026-12-21T12:00:00Z".parse().unwrap()
}

fn inputs() -> StatusInputs {
    StatusInputs {
        config_version: "c0ffee".into(),
        settings: json!({ "enabled": true }),
        quota_max_gb: 2,
        hot_max_gb: Some(1),
        now: now(),
        sink: SinkHealth {
            healthy_until: Some(now() + TimeDelta::seconds(30)),
            outage_since: None,
        },
        outbox_depth: 4,
        oldest_day: Some(day("2026-12-01")),
        newest_day: Some(day("2026-12-20")),
        archive_bytes: GIB / 2,
        finalized_in_window: vec![day("2026-12-19"), day("2026-12-20")],
        hot_days: Some(vec![
            HotDay {
                day: day("2026-12-19"),
                bytes: 100,
                manifest: Some(push_audit::Hash::ZERO),
                rehydrated_until: None,
            },
            HotDay {
                day: day("2026-12-20"),
                bytes: 50,
                manifest: None,
                rehydrated_until: None,
            },
        ]),
        lock: Some(LockSeen {
            verified: true,
            backend: "azure",
            at: Timestamp(now()),
        }),
        bridges: BridgeStatus::not_tracked(),
        families: Families::default(),
        tiers: Tiers::default(),
        copies: Default::default(),
        holds: HoldCounts::default(),
        retention: PassState::default(),
    }
}

#[test]
fn the_archive_shows_its_use_of_the_quota_and_its_oldest_and_newest_day() {
    let status = build(&inputs());

    assert_eq!(status.archive.bytes, GIB / 2);
    assert_eq!(status.archive.quota_bytes, 2 * GIB);
    assert_eq!(status.archive.used_percent, 25.0);
    assert_eq!(status.archive.oldest_day, Some(day("2026-12-01")));
    assert_eq!(status.archive.newest_day, Some(day("2026-12-20")));
    assert_eq!(status.config_version, "c0ffee");
}

#[test]
fn an_empty_trail_has_no_days_and_no_use() {
    let empty = StatusInputs {
        oldest_day: None,
        newest_day: None,
        archive_bytes: 0,
        finalized_in_window: Vec::new(),
        outbox_depth: 0,
        ..inputs()
    };

    let status = build(&empty);

    assert_eq!(status.archive.used_percent, 0.0);
    assert_eq!(status.archive.oldest_day, None);
    assert_eq!(status.hot.days_behind, 0);
    assert!(!status.hot.hot_behind);
}

#[test]
fn a_zero_quota_does_not_divide() {
    let status = build(&StatusInputs {
        quota_max_gb: 0,
        ..inputs()
    });

    assert_eq!(status.archive.used_percent, 0.0);
}

#[test]
fn a_verified_lock_and_an_unverified_one_are_told_apart() {
    let verified = build(&inputs()).immutability;
    let unverified = build(&StatusInputs {
        lock: Some(LockSeen {
            verified: false,
            backend: "file",
            at: Timestamp(now()),
        }),
        ..inputs()
    })
    .immutability;
    let unknown = build(&StatusInputs {
        lock: None,
        ..inputs()
    })
    .immutability;

    assert_eq!(verified.state, "verified");
    assert_eq!(verified.verified_at, Some(Timestamp(now())));
    assert_eq!(verified.backend, "azure");
    assert_eq!(
        (unverified.state, unverified.verified_at),
        ("unverified", None)
    );
    assert_eq!(unverified.backend, "file");
    assert_eq!(unknown.state, "unverified");
}

#[test]
fn finalized_days_without_a_marker_are_the_hot_backlog() {
    let status = build(&inputs());

    assert!(status.hot.enabled);
    assert_eq!((status.hot.days, status.hot.bytes), (2, 150));
    assert_eq!(status.hot.days_behind, 1);
    assert!(status.hot.hot_behind);
    assert_eq!(status.hot.max_bytes, Some(GIB));
}

#[test]
fn a_store_that_is_off_has_no_backlog() {
    let status = build(&StatusInputs {
        hot_days: None,
        ..inputs()
    });

    assert!(!status.hot.enabled);
    assert!(!status.hot.hot_behind);
}

#[test]
fn the_sink_is_healthy_only_with_a_fresh_heartbeat_and_no_open_outage() {
    let health = |until: Option<i64>, outage: bool| {
        build(&StatusInputs {
            sink: SinkHealth {
                healthy_until: until.map(|seconds| now() + TimeDelta::seconds(seconds)),
                outage_since: outage.then(now),
            },
            ..inputs()
        })
        .sink
    };

    assert!(health(Some(10), false).healthy);
    assert!(!health(Some(-10), false).healthy);
    assert!(!health(None, false).healthy);
    assert!(!health(Some(10), true).healthy);
    assert_eq!(health(Some(10), false).outbox_depth, 4);
}

#[tokio::test]
async fn the_bridges_of_a_fake_source_are_not_tracked() {
    assert_eq!(
        NotTracked.report().await.unwrap(),
        BridgeStatus::not_tracked()
    );
}

#[test]
fn the_status_is_json_with_the_documented_fields() {
    let json = serde_json::to_value(build(&inputs())).unwrap();

    for field in [
        "config_version",
        "settings",
        "archive",
        "hot",
        "sink",
        "immutability",
        "bridges",
    ] {
        assert!(json.get(field).is_some(), "{field}");
    }
    assert_eq!(json["sink"]["healthy"], true);
    assert_eq!(json["bridges"]["tracked"], false);
}

struct Fake {
    fail: bool,
}

#[async_trait::async_trait]
impl StatusSources for Fake {
    async fn sink_health(&self) -> Result<SinkHealth, StatusError> {
        Ok(inputs().sink)
    }

    async fn outbox_depth(&self) -> Result<i64, StatusError> {
        Ok(7)
    }

    async fn ledger_span(
        &self,
        window_days: i64,
        today: Day,
    ) -> Result<sources::LedgerSpan, StatusError> {
        assert_eq!((window_days, today), (3, day("2026-12-21")));
        if self.fail {
            return Err(StatusError::Read("the ledger is down".into()));
        }
        Ok(sources::LedgerSpan {
            oldest_day: Some(day("2026-12-01")),
            newest_day: Some(day("2026-12-20")),
            finalized_in_window: vec![day("2026-12-20")],
        })
    }

    async fn hot_days(&self) -> Result<Option<Vec<HotDay>>, StatusError> {
        Ok(None)
    }

    async fn archive_bytes(&self) -> Result<u64, StatusError> {
        Ok(GIB)
    }

    fn lock(&self) -> Option<LockSeen> {
        inputs().lock
    }

    async fn bridges(&self) -> Result<BridgeStatus, StatusError> {
        NotTracked.report().await
    }
}

fn settings() -> StatusSettings {
    StatusSettings {
        config_version: "c0ffee".into(),
        settings: json!({ "enabled": true }),
        quota_max_gb: 4,
        hot_max_gb: None,
        hot_window_days: 3,
        lifecycle: Rules::default(),
    }
}

#[tokio::test]
async fn the_status_is_collected_from_the_sources_as_of_now() {
    let status = collect(&Fake { fail: false }, &settings(), now())
        .await
        .unwrap();

    assert_eq!(status.sink.outbox_depth, 7);
    assert_eq!(status.archive.used_percent, 25.0);
    assert_eq!(status.archive.newest_day, Some(day("2026-12-20")));
    assert!(!status.hot.enabled);
    assert_eq!(status.immutability.state, "verified");
}

#[tokio::test]
async fn a_source_that_fails_fails_the_status() {
    let failed = collect(&Fake { fail: true }, &settings(), now()).await;

    assert!(matches!(failed, Err(StatusError::Read(_))));
}

#[test]
fn the_lock_state_is_set_once_and_read_by_every_clone() {
    let state = LockState::default();
    let reader = state.clone();
    assert_eq!(reader.get(), None);

    state.set(inputs().lock.unwrap());

    assert_eq!(reader.get(), inputs().lock);
}

#[test]
fn a_tracked_status_lists_the_agents_that_did_not_report() {
    let status = BridgeStatus {
        tracked: true,
        detail: Some(BridgeDetail {
            agents: 3,
            reporting: 2,
            without_support: vec![SilentAgent {
                agent_id: uuid::Uuid::from_u128(7),
                last_report: None,
            }],
        }),
    };

    let json = serde_json::to_value(&status).unwrap();

    assert_eq!(
        json,
        serde_json::json!({
            "tracked": true,
            "agents": 3,
            "reporting": 2,
            "without_support": [{ "agent_id": "00000000-0000-0000-0000-000000000007" }]
        })
    );
    assert_eq!(
        serde_json::to_value(BridgeStatus::not_tracked()).unwrap(),
        serde_json::json!({ "tracked": false })
    );
}

#[test]
fn the_archive_size_is_split_by_family_share_and_the_quota_level_shows() {
    let mut archive = FamilySizes::default();
    archive.add_counted("messages", 300, 3);
    archive.add_counted("edits", 100, 1);
    let mut hot = FamilySizes::default();
    hot.add_counted("messages", 40, 1);

    let status = build(&StatusInputs {
        archive_bytes: 1800 * (GIB / 1000),
        families: Families { archive, hot },
        ..inputs()
    });

    assert_eq!(status.archive.quota_level, QuotaLevel::Warn80);
    assert_eq!(status.archive.families["messages"], 1350 * (GIB / 1000));
    assert_eq!(status.archive.families["edits"], 450 * (GIB / 1000));
    assert_eq!(status.hot.families["messages"], 40);
}

#[test]
fn a_trail_without_sizes_has_no_family_and_a_json_level() {
    let json = serde_json::to_value(build(&inputs())).unwrap();

    assert_eq!(json["archive"]["quota_level"], "ok");
    assert_eq!(json["archive"]["families"], json!({}));
}

#[test]
fn the_bytes_of_the_day_objects_are_counted_in_each_tier() {
    let version = |tier, size, days| ObjectVersion {
        name: "days/0/a".into(),
        version: "v".into(),
        delete_marker: false,
        written: Some(now() - TimeDelta::days(days)),
        tier: Some(tier),
        size: Some(size),
    };
    let versions = [
        version(Tier::Hot, 10, 1),
        version(Tier::Hot, 5, 2),
        version(Tier::Archive, 100, 400),
    ];
    let rules = Rules {
        archive_after_days: Some(365),
        delete_after_days: 737,
        ..Rules::default()
    };

    let tiers = Tiers::of(&versions, &rules, now());
    let status = build(&StatusInputs { tiers, ..inputs() });

    assert_eq!(status.archive.tiers["hot"], 15);
    assert_eq!(status.archive.tiers["archive"], 100);
    assert!(!status.archive.tiering_lagging && !status.archive.expiry_lagging);
}

#[test]
fn the_copy_backlog_shows_how_many_wait_how_long_and_how_often_they_failed() {
    let queue = CopyQueue {
        pending: 3,
        oldest_queued_at: Some(now() - TimeDelta::seconds(600)),
        max_attempts: 9,
    };

    let status = build(&StatusInputs {
        copies: queue,
        ..inputs()
    });
    let idle = build(&inputs());

    assert_eq!(
        (
            status.attachment_copies.pending,
            status.attachment_copies.oldest_age_seconds,
            status.attachment_copies.max_attempts
        ),
        (3, 600, 9)
    );
    assert_eq!(idle.attachment_copies.oldest_age_seconds, 0);
}

#[test]
fn the_status_shows_when_a_retention_pass_was_complete_and_that_the_last_failed() {
    let mut inputs = inputs();
    let none = json!({ "last_complete_at": null, "last_failed": false });
    let shown = |inputs: &StatusInputs| serde_json::to_value(build(inputs)).unwrap();
    assert_eq!(shown(&inputs)["retention"], none);

    inputs.retention = PassState {
        last_complete_at: Some(now()),
        last_failed: true,
    };
    let failed = json!({ "last_complete_at": "2026-12-21T12:00:00Z", "last_failed": true });
    assert_eq!(shown(&inputs)["retention"], failed);
}

#[test]
fn the_legal_holds_show_what_push_audit_did_not_set_and_what_was_refused() {
    let mut inputs = inputs();
    inputs.holds = HoldCounts {
        own: 3,
        refused: 1,
        not_own: 2,
    };
    let json = serde_json::to_value(build(&inputs)).unwrap();
    assert_eq!(
        json["archive"]["legal_holds"],
        serde_json::json!({ "own": 3, "refused": 1, "not_own": 2 })
    );
}
