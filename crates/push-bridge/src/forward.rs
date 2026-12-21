//! The client's events, passed on to the bridge loop that runs.

use std::sync::{Arc, Mutex, PoisonError};

use push_sdk::{Event, Events};
use tokio::sync::mpsc;

/// Forwards the client's events to the bridge loop that currently runs: the returned
/// sender is replaced for each loop. Events between loops are dropped.
pub fn forward(mut events: Events) -> Arc<Mutex<mpsc::Sender<Event>>> {
    let (closed, _) = mpsc::channel(1);
    let target = Arc::new(Mutex::new(closed));
    let current = Arc::clone(&target);
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            let sender = current
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let _ = sender.send(event).await;
        }
    });
    target
}
