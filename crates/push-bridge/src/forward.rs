//! The client's events, passed on to the bridge loop that runs.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use push_sdk::{Event, Events};
use tokio::sync::mpsc;

use crate::messenger::EVENT_QUEUE;

/// Where events come from; `None` once there are no more.
#[async_trait]
pub trait EventSource: Send + 'static {
    async fn next_event(&mut self) -> Option<Event>;
}

#[async_trait]
impl EventSource for Events {
    async fn next_event(&mut self) -> Option<Event> {
        self.next().await
    }
}

/// Forwards the client's events to the bridge loop that currently runs: the returned
/// sender is replaced for each loop. Events between loops are dropped.
pub fn forward(mut events: impl EventSource) -> Arc<Mutex<mpsc::Sender<Event>>> {
    let (closed, _) = mpsc::channel(1);
    let target = Arc::new(Mutex::new(closed));
    let current = Arc::clone(&target);
    tokio::spawn(async move {
        while let Some(event) = events.next_event().await {
            let sender = current
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let _ = sender.send(event).await;
        }
    });
    target
}

/// Makes a new receiver the target of [`forward`]. It gets `first` before any new event.
pub fn listen(target: &Mutex<mpsc::Sender<Event>>, first: Vec<Event>) -> mpsc::Receiver<Event> {
    let (sender, receiver) = mpsc::channel(EVENT_QUEUE + first.len());
    for event in first {
        let _ = sender.try_send(event);
    }
    *target.lock().unwrap_or_else(PoisonError::into_inner) = sender;
    receiver
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use push_sdk::{Client, Config, ConnectionState, MemorySecretStore};

    use super::*;

    #[async_trait]
    impl EventSource for mpsc::Receiver<Event> {
        async fn next_event(&mut self) -> Option<Event> {
            self.recv().await
        }
    }

    fn event(state: ConnectionState) -> Event {
        Event::ConnectionStateChanged(state)
    }

    async fn next(receiver: &mut mpsc::Receiver<Event>) -> Option<Event> {
        tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("an event in time")
    }

    #[tokio::test]
    async fn events_reach_the_present_loop_and_then_the_one_that_replaces_it() {
        let (source, events) = mpsc::channel(8);
        let target = forward(events);

        let earlier = event(ConnectionState::Offline);
        let mut first = listen(&target, vec![earlier.clone()]);
        assert_eq!(next(&mut first).await, Some(earlier));
        source
            .send(event(ConnectionState::Connecting))
            .await
            .unwrap();
        assert_eq!(
            next(&mut first).await,
            Some(event(ConnectionState::Connecting))
        );

        let mut second = listen(&target, Vec::new());
        source.send(event(ConnectionState::Offline)).await.unwrap();
        assert_eq!(
            next(&mut second).await,
            Some(event(ConnectionState::Offline))
        );
        assert_eq!(next(&mut first).await, None, "the first loop is let go");
    }

    #[tokio::test]
    async fn a_client_is_a_source_of_events() {
        // Nothing is signed in, so the client reaches no server.
        let config = Config::new(
            "https://push.example.com",
            "wss://push.example.com/v1/socket",
            ":memory:",
        );
        let (client, events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
        let target = forward(events);
        let mut listener = listen(&target, Vec::new());

        client.connect().unwrap();

        assert_eq!(
            next(&mut listener).await,
            Some(event(ConnectionState::Connecting))
        );
        client.close().await.unwrap();
    }
}
