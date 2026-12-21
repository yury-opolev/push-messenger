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
