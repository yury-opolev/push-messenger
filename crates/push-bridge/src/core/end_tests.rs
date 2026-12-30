//! What ends the bridge.

use push_sdk::{ConnectionState, Event};

use super::BridgeError;
use super::tests::Harness;

#[tokio::test(start_paused = true)]
async fn signing_out_and_removal_stop_the_bridge() {
    for (event, expected) in [
        (Event::SignedOut, BridgeError::SignedOut),
        (
            Event::ConnectionStateChanged(ConnectionState::SignedOut),
            BridgeError::SignedOut,
        ),
        (Event::DeviceRemoved, BridgeError::DeviceRemoved),
        (Event::OpenedElsewhere, BridgeError::OpenedElsewhere),
        (
            Event::ConnectionStateChanged(ConnectionState::SessionInUse),
            BridgeError::SessionInUse,
        ),
    ] {
        let mut h = Harness::started().await;
        h.messenger.inject(event);
        assert_eq!(h.run.take().unwrap().await.unwrap(), Err(expected));
        assert!(h.backend.calls().contains(&"stop".to_owned()));
    }
    let mut h = Harness::started().await;
    assert_eq!(h.stop().await, Ok(()));
    assert_eq!(h.backend.calls().last().map(String::as_str), Some("stop"));
}
