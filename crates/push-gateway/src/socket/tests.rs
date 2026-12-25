use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::routing::get;
use push_proto::v1::Response;

use super::*;
use crate::connection_log::StrangerLines;

/// Sends big frames until it cannot, then drops the socket.
async fn flood(upgrade: WebSocketUpgrade) -> axum::response::Response {
    upgrade.on_upgrade(|socket| async {
        let log = ConnectionLog::open(StrangerLines::default());
        let mut client = ClientSocket::new(socket, log);
        let big = Response {
            request_id: u64::MAX,
            ..Response::default()
        };
        while send(&mut client, Body::Response(big.clone())).await.is_ok() {}
    })
}

/// On one thread, so that the task of the socket writes to this test's log.
#[tokio::test]
async fn a_frame_that_cannot_be_sent_ends_the_connection_as_write_failed() {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&lines);
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || Writer(Arc::clone(&writer)))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let router = Router::new().route("/", get(flood));
    tokio::spawn(axum::serve(listener, router).into_future());

    let (socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    drop(socket);
    let text = || String::from_utf8(lines.lock().unwrap().clone()).unwrap();
    let written = async {
        while !text().contains("connection ended") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let in_time = tokio::time::timeout(Duration::from_secs(20), written).await;
    assert!(in_time.is_ok());
    let text = text();
    assert!(text.contains(r#""reason":"write_failed""#), "{text}");
    assert_eq!(text.matches("connection ended").count(), 1);
}

struct Writer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
