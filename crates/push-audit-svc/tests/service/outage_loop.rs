//! An outage seen by the real run loop: it is noticed before the first cycle acknowledges
//! the rows that waited, so its record counts them.

use std::time::Duration;

use push_audit::record::Timestamp;
use push_audit_svc::archive::staging;
use push_audit_svc::{Settings, drain_until};
use push_store::Connector;
use tokio_util::sync::CancellationToken;

use crate::common::memory;
use crate::sink_state::{offer, runtime, trail};
use crate::world::World;

/// The staged lines of today that hold a `sink.outage` record.
async fn staged_outages(stores: &push_audit_svc::archive::Stores) -> Vec<String> {
    let segment = push_audit::Segment {
        day: Timestamp(chrono::Utc::now()).day(),
        shard: 0,
    };
    let parts = staging::read(stores, segment).await.unwrap_or_default();
    parts
        .into_iter()
        .flat_map(|part| part.lines)
        .filter(|line| line.contains("\"kind\":\"sink.outage\""))
        .collect()
}

#[tokio::test]
async fn refusals_before_a_session_count_the_backlog_that_its_first_cycle_drains() {
    let world = World::new().await;
    let runtime = runtime(&world);
    assert!(offer(&runtime, 1, true).await);
    assert!(!offer(&runtime, 1, true).await);
    let memory = memory();
    let connector = Connector::from_options(world.drain_options());
    let shutdown = CancellationToken::new();
    let settings = Settings {
        interval: Duration::from_millis(50),
        ..Settings::default()
    };
    let trail = trail();
    let watching = async {
        for _ in 0..200 {
            if !staged_outages(&memory.stores).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        shutdown.cancel();
    };

    tokio::join!(
        drain_until(&connector, &memory.stores, &trail, settings, &shutdown),
        watching
    );

    let outages = staged_outages(&memory.stores).await;
    assert_eq!(outages.len(), 1, "{outages:?}");
    assert!(outages[0].contains("\"buffered\":1"), "{}", outages[0]);
    assert!(outages[0].contains("\"refused\":1"), "{}", outages[0]);
}
