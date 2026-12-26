//! A connection to Redis that a test can hold up, to do something in the middle of a call.

use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// Passes the commands on to Redis, but keeps them back while it is closed.
pub(crate) struct Gate {
    /// Where to connect instead.
    pub(crate) address: String,
    is_open: Arc<watch::Sender<bool>>,
    is_waiting: watch::Receiver<bool>,
}

impl Gate {
    /// An open gate before the Redis at `address`.
    pub(crate) async fn start(address: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gate = listener.local_addr().unwrap().to_string();
        let is_open = Arc::new(watch::Sender::new(true));
        let (waiting, is_waiting) = watch::channel(false);
        let (address, opened) = (address.to_owned(), is_open.subscribe());
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let redis = TcpStream::connect(&address).await.unwrap();
                tokio::spawn(pass(client, redis, opened.clone(), waiting.clone()));
            }
        });
        Self {
            address: gate,
            is_open,
            is_waiting,
        }
    }

    pub(crate) fn close(&self) {
        self.is_open.send_replace(false);
    }

    /// Waits until a command is kept back.
    pub(crate) async fn is_reached(&mut self) {
        self.is_waiting.wait_for(|waits| *waits).await.unwrap();
    }

    pub(crate) fn open(&self) {
        self.is_open.send_replace(true);
    }
}

async fn pass(
    client: TcpStream,
    redis: TcpStream,
    mut opened: watch::Receiver<bool>,
    waiting: watch::Sender<bool>,
) {
    let (mut commands, mut to_client) = client.into_split();
    let (mut answers, mut to_redis) = redis.into_split();
    tokio::spawn(async move { copy(&mut answers, &mut to_client).await });
    let mut buffer = [0; 4096];
    while let Ok(count @ 1..) = commands.read(&mut buffer).await {
        if !*opened.borrow() {
            waiting.send_replace(true);
        }
        let is_over = opened.wait_for(|is_open| *is_open).await.is_err();
        if is_over || to_redis.write_all(&buffer[..count]).await.is_err() {
            return;
        }
    }
}
