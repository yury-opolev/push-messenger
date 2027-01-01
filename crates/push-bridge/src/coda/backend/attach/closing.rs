//! What a program that closes does with the texts that it has.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::not_running;
use super::AttachBackend;
use crate::backend::BackendError;

/// What a cancelled request has as its code.
const CANCELLED: &str = "-32800";
/// The pipe of a program that closes ends within this time after it cancelled its requests.
const CLOSES_WITHIN: Duration = Duration::from_secs(2);

impl AttachBackend {
    /// `call` gives a text to the program. A program that closes cancels what it has, right before
    /// the pipe ends: then it did not run because nobody is there, and not because somebody
    /// stopped it.
    pub(super) async fn unless_it_closes<T>(
        &self,
        call: impl Future<Output = Result<T, BackendError>>,
    ) -> Result<T, BackendError> {
        let stops = self.stops.load(Ordering::SeqCst);
        let result = call.await;
        let is_cancelled = matches!(&result, Err(error) if error.code == CANCELLED);
        if !is_cancelled || self.stops.load(Ordering::SeqCst) != stops {
            return result;
        }
        let closed = self.session.peer.closed();
        match tokio::time::timeout(CLOSES_WITHIN, closed).await {
            Ok(()) => Err(not_running("session/prompt", "exited")),
            Err(_) => result,
        }
    }
}
