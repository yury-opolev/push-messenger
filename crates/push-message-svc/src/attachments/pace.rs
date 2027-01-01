//! How long a body may take to arrive: in every `stall` of waiting it must bring as many
//! bytes as its least speed gives. A body that stops, or comes far too slowly, ends with
//! `DEADLINE_EXCEEDED`, which frees its place. Only the time spent waiting for the sender
//! counts: a slow store is not their fault. The first byte has a third of `stall` and
//! at least [`FIRST_BYTE`], as a sender with something to send begins at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{Stream, StreamExt, stream};
use push_proto::internal::v1::{ChunkPart, UploadPart, chunk_part, upload_part};
use push_proto::v1::ErrorCode;
use tokio::time::{Instant, timeout};
use tonic::{Code, Status};

use super::refused;
use crate::files_config::ReceivingConfig;

/// The bytes that a part carries.
pub(super) trait Carries {
    fn carried(&self) -> u64;
}

impl Carries for UploadPart {
    fn carried(&self) -> u64 {
        match &self.part {
            Some(upload_part::Part::Chunk(chunk)) => chunk.len() as u64,
            _ => 0,
        }
    }
}

impl Carries for ChunkPart {
    fn carried(&self) -> u64 {
        match &self.part {
            Some(chunk_part::Part::Chunk(chunk)) => chunk.len() as u64,
            _ => 0,
        }
    }
}

/// The least time for the first byte.
const FIRST_BYTE: Duration = Duration::from_secs(5);

/// How fast a body must come.
#[derive(Debug, Clone, Copy)]
pub(super) struct Pace {
    stall: Duration,
    /// The bytes due in each `stall`.
    due: u64,
}

impl From<ReceivingConfig> for Pace {
    fn from(config: ReceivingConfig) -> Self {
        Self {
            stall: config.stall,
            due: config.min_bytes_per_second * config.stall.as_secs(),
        }
    }
}

fn too_slow() -> Status {
    refused(
        Code::DeadlineExceeded,
        ErrorCode::Unavailable,
        "the upload came too slowly",
    )
}

/// A body on its way, with what is still due before `left` is over.
struct Waiting<S> {
    parts: S,
    left: Duration,
    missing: u64,
    received: Arc<AtomicU64>,
}

impl Pace {
    /// `parts` at this pace; the bytes that arrive are added to `received`.
    pub(super) fn keep<T: Carries + Send + 'static>(
        self,
        parts: impl Stream<Item = Result<T, Status>> + Unpin + Send + 'static,
        received: Arc<AtomicU64>,
    ) -> impl Stream<Item = Result<T, Status>> + Unpin + Send + 'static {
        let waiting = Waiting {
            parts,
            left: (self.stall / 3).max(FIRST_BYTE),
            missing: 1,
            received,
        };
        Box::pin(stream::unfold(Some(waiting), move |waiting| async move {
            self.next(waiting?).await
        }))
    }

    async fn next<T: Carries, S>(
        self,
        mut waiting: Waiting<S>,
    ) -> Option<(Result<T, Status>, Option<Waiting<S>>)>
    where
        S: Stream<Item = Result<T, Status>> + Unpin,
    {
        let asked = Instant::now();
        let Ok(next) = timeout(waiting.left, waiting.parts.next()).await else {
            return Some((Err(too_slow()), None));
        };
        // A body that fails is its sender's, whatever the transport calls it.
        let part = next?.map_err(|status| Status::cancelled(status.message()));
        let bytes = part.as_ref().map_or(0, Carries::carried);
        waiting.received.fetch_add(bytes, Ordering::Relaxed);
        if bytes >= waiting.missing {
            (waiting.left, waiting.missing) = (self.stall, self.due);
        } else {
            waiting.left = waiting.left.saturating_sub(asked.elapsed());
            waiting.missing -= bytes;
        }
        Some((part, Some(waiting)))
    }
}

#[cfg(test)]
mod tests;
