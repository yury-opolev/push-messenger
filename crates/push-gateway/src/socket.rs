//! A client's WebSocket together with its log: every frame is counted, and no close goes
//! without its reason.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use push_proto::v1::frame::Body;
use push_proto::{FrameError, close, decode_frame, encode_frame};
use tokio_tungstenite::tungstenite::Error as SocketError;
use tokio_tungstenite::tungstenite::error::ProtocolError;

use crate::connection_log::{ConnectionLog, EndReason, EndedBy};

/// How long sending one frame may take; a client that does not read is cut off.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long closing a connection may take: sending the close frame and hearing the
/// client's answer.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// The connection was closed, or must be.
#[derive(Debug)]
pub(crate) struct Closed;

/// How the server closes a connection: the reason is for the log, the code and the text
/// are for the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Close {
    pub reason: EndReason,
    pub code: u16,
    pub text: &'static str,
}

impl Close {
    pub const fn new(reason: EndReason, code: u16, text: &'static str) -> Self {
        Self { reason, code, text }
    }
}

pub(crate) const SHUTTING_DOWN: Close = Close::new(
    EndReason::SHUTTING_DOWN,
    close::SHUTTING_DOWN,
    "server shutting down",
);

/// A message that counts as a frame.
#[derive(Debug)]
pub(crate) enum Received {
    Frame(Box<Result<Body, FrameError>>),
    /// The protocol is binary only.
    Text,
}

/// What reading the socket gives.
pub(crate) type Incoming = Option<Result<Message, axum::Error>>;

pub(crate) struct ClientSocket {
    socket: WebSocket,
    pub log: ConnectionLog,
}

impl ClientSocket {
    pub fn new(socket: WebSocket, log: ConnectionLog) -> Self {
        Self { socket, log }
    }

    pub async fn recv(&mut self) -> Incoming {
        self.socket.recv().await
    }

    /// The frame in `message`. `None` for WebSocket pings, which the library answers;
    /// [`Closed`] when the connection ended.
    pub async fn take(&mut self, message: Incoming) -> Result<Option<Received>, Closed> {
        match message {
            Some(Ok(Message::Binary(bytes))) => {
                let frame = decode_frame(&bytes);
                self.log.received(frame.as_ref().ok());
                Ok(Some(Received::Frame(Box::new(frame))))
            }
            Some(Ok(Message::Text(_))) => {
                self.log.received(None);
                Ok(Some(Received::Text))
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => Ok(None),
            Some(Ok(Message::Close(frame))) => {
                // The client's reason is free text, so only its code is kept.
                let code = frame.map(|frame| frame.code);
                self.log
                    .end(EndedBy::Client, EndReason::CLIENT_CLOSED, code);
                Err(Closed)
            }
            Some(Err(error)) => {
                self.read_failed(error).await;
                Err(Closed)
            }
            None => {
                self.lost();
                Err(Closed)
            }
        }
    }

    /// A message over the WebSocket limit ends the connection with 1009 (RFC 6455: message
    /// too big); other read errors end it without a word, the peer being gone or broken.
    async fn read_failed(&mut self, error: axum::Error) {
        let Ok(error) = error.into_inner().downcast::<SocketError>() else {
            return self.lost();
        };
        match *error {
            SocketError::Capacity(_) => {
                let close = Close::new(
                    EndReason::FRAME_TOO_BIG,
                    close::MESSAGE_TOO_BIG,
                    "a frame is at most 128 KiB",
                );
                close_with(self, close).await;
            }
            // The usual end of a client that lost its network.
            SocketError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => self.lost(),
            SocketError::Protocol(_) | SocketError::Utf8(_) => {
                self.log
                    .end(EndedBy::Server, EndReason::PROTOCOL_ERROR, None);
            }
            _ => self.lost(),
        }
    }

    fn lost(&mut self) {
        self.log.end(EndedBy::Lost, EndReason::LOST, None);
    }
}

/// Sends one frame. A client that does not take it within 10 s is cut off.
pub(crate) async fn send(client: &mut ClientSocket, body: Body) -> Result<(), Closed> {
    let message = Message::Binary(encode_frame(body).into());
    let by = match tokio::time::timeout(WRITE_TIMEOUT, client.socket.send(message)).await {
        Ok(Ok(())) => {
            client.log.sent();
            return Ok(());
        }
        Ok(Err(_)) => EndedBy::Lost,
        Err(_) => EndedBy::Server,
    };
    client.log.end(by, EndReason::WRITE_FAILED, None);
    Err(Closed)
}

/// Closes the connection (RFC 6455 §7.1.2): sends the close frame, then reads until the
/// client answers it, so the client receives the frame before the connection is dropped;
/// dropping it first can reset the connection and lose the frame. Both together take at
/// most [`CLOSE_TIMEOUT`].
pub(crate) async fn close_with(client: &mut ClientSocket, close: Close) {
    client
        .log
        .end(EndedBy::Server, close.reason, Some(close.code));
    let frame = CloseFrame {
        code: close.code,
        reason: close.text.into(),
    };
    let socket = &mut client.socket;
    let handshake = async {
        if socket.send(Message::Close(Some(frame))).await.is_err() {
            return;
        }
        while let Some(Ok(message)) = socket.recv().await {
            if matches!(message, Message::Close(_)) {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, handshake).await;
}

#[cfg(test)]
mod tests;
