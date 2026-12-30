//! The regular look for unused computers.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::life::{Desk, desk};
use crate::computers::start_sweep;
use crate::computers::sweep::sweep;

const SHORT: Duration = Duration::from_millis(20);
const PATIENCE: Duration = Duration::from_secs(20);

impl Desk {
    /// Waits until a look has ended the computer.
    async fn until_ended(&self) {
        let is_ended = || {
            sqlx::query_scalar::<_, bool>("SELECT ended_at IS NOT NULL FROM auth.computer")
                .fetch_one(&self.world.pool)
        };
        let wait = async {
            while !is_ended().await.unwrap() {
                tokio::time::sleep(SHORT).await;
            }
        };
        tokio::time::timeout(PATIENCE, wait).await.unwrap();
    }
}

#[tokio::test]
async fn it_looks_again_and_again_until_the_shutdown() {
    let desk = desk().await;
    let shutdown = CancellationToken::new();
    let looking = tokio::spawn(sweep(desk.auth.clone(), SHORT, shutdown.clone()));
    for _ in 0..2 {
        desk.leave_unused(90).await;
        desk.until_ended().await;
        desk.reconnect().await;
    }
    shutdown.cancel();
    tokio::time::timeout(PATIENCE, looking)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_look_that_fails_does_not_stop_it() {
    let desk = desk().await;
    let shutdown = CancellationToken::new();
    desk.world.pool.close().await;
    let looking = tokio::spawn(sweep(desk.auth.clone(), SHORT, shutdown.clone()));
    tokio::time::sleep(SHORT * 10).await;
    assert!(!looking.is_finished());
    shutdown.cancel();
    tokio::time::timeout(PATIENCE, looking)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn the_server_starts_it_only_with_computers() {
    let desk = desk().await;
    desk.leave_unused(90).await;
    let shutdown = CancellationToken::new();
    start_sweep(desk.auth.clone().with_computers(None), shutdown.clone());
    start_sweep(desk.auth.clone(), shutdown.clone());
    desk.until_ended().await;
    shutdown.cancel();
}
