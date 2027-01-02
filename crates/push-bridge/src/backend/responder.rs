//! The answer's way back to the backend.

use std::fmt;

use tokio::sync::oneshot;

use super::{Answer, RequestKind};

/// A request from the agent together with the way to answer it.
#[derive(Debug)]
pub struct BackendRequest {
    pub kind: RequestKind,
    /// The program sent a part of the text only.
    pub is_cut: bool,
    pub responder: Responder,
}

/// The way back to the backend for one request. Dropping it without answering declines.
pub struct Responder(oneshot::Sender<Answer>);

impl Responder {
    /// A responder and the receiver its answer arrives on (an error there means declined).
    pub fn new() -> (Self, oneshot::Receiver<Answer>) {
        let (sender, receiver) = oneshot::channel();
        (Self(sender), receiver)
    }

    /// The backend stopped waiting for the answer.
    pub fn is_withdrawn(&self) -> bool {
        self.0.is_closed()
    }

    /// Sends the answer; a backend that stopped waiting is no error.
    pub fn answer(self, answer: Answer) {
        let _ = self.0.send(answer);
    }
}

impl fmt::Debug for Responder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Responder")
    }
}

#[cfg(test)]
mod tests;
