//! The run loop with a hot store: records reach it as they are drained.

use std::time::Duration;

use push_audit_svc::hot::keeper::{Keeper, Limits};
use push_audit_svc::{Pipeline, Settings, Trail, drain_with};
use push_store::Connector;
use tokio_util::sync::CancellationToken;

use crate::common::memory;
use crate::hot_world::HotWorld;
use crate::world::{World, queue};

#[tokio::test]
async fn a_drain_session_feeds_the_hot_store_and_its_keeper_makes_the_partitions() {
    let world = World::new().await;
    let hot_world = HotWorld::new().await;
    let memory = memory();
    let mut owner = world.owner.acquire().await.unwrap();
    for subject in 1..=3 {
        queue(&mut owner, subject).await;
    }
    let limits = Limits {
        days: 3,
        max_bytes: None,
    };
    let settings = Settings {
        interval: Duration::from_millis(50),
        hot_interval: Duration::from_millis(100),
        ..Settings::default()
    };
    let keeper = Keeper::new(hot_world.hot().await, limits, settings.hot_interval, 0);
    let trail = Trail::of(&push_audit::AuditConfig::default());
    let pipeline = Pipeline {
        trail: &trail,
        keeper: Some(&keeper),
        sealer: None,
        forwarders: None,
    };
    let connector = Connector::from_options(world.drain_options());
    let shutdown = CancellationToken::new();

    let draining = drain_with(&connector, &memory.stores, pipeline, settings, &shutdown);
    let watching = async {
        world.drained().await;
        for _ in 0..100 {
            if hot_world.rows().await >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        shutdown.cancel();
    };
    tokio::join!(draining, watching);

    assert!(hot_world.rows().await >= 3);
    let days = keeper.hot().maintenance().days().await.unwrap();
    assert!(days.len() >= 7, "{}", days.len());
}

#[tokio::test]
async fn every_pass_of_the_keeper_asks_for_fresh_connection_options() {
    let world = World::new().await;
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let options = || {
        asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        world.drain_options()
    };
    let keeper = Keeper::new(
        push_audit_svc::hot::Hot::none(),
        Limits {
            days: 3,
            max_bytes: None,
        },
        Duration::from_millis(20),
        0,
    );
    let stores = memory().stores;
    let stop = CancellationToken::new();
    let wake = tokio::sync::Notify::new();
    let stopper = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        stopper.cancel();
    });

    keeper.run(&options, &stores, &wake, &stop).await;

    assert!(asked.load(std::sync::atomic::Ordering::SeqCst) >= 3);
}

#[tokio::test]
async fn a_hot_database_that_is_down_does_not_stop_the_drain_or_its_heartbeat() {
    let world = World::new().await;
    let memory = memory();
    let mut owner = world.owner.acquire().await.unwrap();
    queue(&mut owner, 1).await;
    let down = Connector::from_url("postgres://audit@127.0.0.1:1/push_audit").unwrap();
    let hot = push_audit_svc::hot::Hot::postgres(&down, &Default::default());
    let settings = Settings {
        interval: Duration::from_millis(50),
        heartbeat: Duration::from_millis(50),
        hot_interval: Duration::from_millis(100),
        ..Settings::default()
    };
    let limits = Limits {
        days: 3,
        max_bytes: None,
    };
    let keeper = Keeper::new(hot, limits, settings.hot_interval, 0);
    let trail = Trail::of(&push_audit::AuditConfig::default());
    let pipeline = Pipeline {
        trail: &trail,
        keeper: Some(&keeper),
        sealer: None,
        forwarders: None,
    };
    let connector = Connector::from_options(world.drain_options());
    let shutdown = CancellationToken::new();

    let draining = drain_with(&connector, &memory.stores, pipeline, settings, &shutdown);
    let watching = async {
        world.drained().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        shutdown.cancel();
    };
    tokio::join!(draining, watching);

    assert!(world.outbox().await.is_empty());
    let until: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT healthy_until FROM messaging.audit_sink_state")
            .fetch_one(&world.owner)
            .await
            .unwrap();
    assert!(until.is_some_and(|until| until > chrono::Utc::now()));
}
