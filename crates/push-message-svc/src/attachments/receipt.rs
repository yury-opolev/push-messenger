//! What the bytes of an upload count as when it ends without a stored file. A stored one counts
//! in the transaction of its row; any other counts here: a refused one, one that comes too
//! slowly, and one whose connection ends. Bytes that the service itself lost count for nobody.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::future::BoxFuture;
use push_domain::{AttachmentKind, Clock, Messaging, Notifier, Store, UploadSessionId, UserId};
use tonic::{Code, Status};

/// Whose bytes arrive, and what for.
#[derive(Debug, Clone, Copy)]
pub(super) enum Arriving {
    /// An upload in one request.
    Upload(UserId, AttachmentKind),
    /// The next chunk of a session of this user.
    Chunk(UserId, UploadSessionId),
}

type Count = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// Counts the bytes that arrived unless the upload is stored. Dropped undecided, as when the
/// connection ends, it counts them in a task of its own.
pub(super) struct Receipt {
    received: Arc<AtomicU64>,
    count: Option<Count>,
}

impl Receipt {
    pub(super) fn new<S, C, N>(messaging: &Arc<Messaging<S, C, N>>, arriving: Arriving) -> Self
    where
        S: Store + 'static,
        C: Clock + 'static,
        N: Notifier + 'static,
    {
        let received = Arc::new(AtomicU64::new(0));
        let (messaging, arrived) = (Arc::clone(messaging), Arc::clone(&received));
        let count: Count = Box::new(move || {
            Box::pin(async move {
                let bytes = arrived.load(Ordering::Relaxed);
                if bytes > 0 {
                    note(&messaging, arriving, bytes).await;
                }
            })
        });
        Self {
            received,
            count: Some(count),
        }
    }

    /// Where the bytes that arrive are added up.
    pub(super) fn received(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.received)
    }

    /// The upload ended. `stored` says of an answer whether the bytes are stored. The count has a
    /// task of its own, so it goes on when the caller is dropped while it waits.
    pub(super) async fn settle<T>(
        mut self,
        result: &Result<T, Status>,
        stored: impl FnOnce(&T) -> bool,
    ) {
        let count = self.count.take();
        let is_kept = match result {
            Ok(reply) => stored(reply),
            Err(status) => matches!(
                status.code(),
                Code::Unavailable | Code::Internal | Code::Unknown
            ),
        };
        if let Some(count) = count.filter(|_| !is_kept) {
            // It fails only when the service stops.
            let _ = tokio::spawn(count()).await;
        }
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        let runtime = tokio::runtime::Handle::try_current();
        if let (Some(count), Ok(runtime)) = (self.count.take(), runtime) {
            runtime.spawn(count());
        }
    }
}

async fn note<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    arriving: Arriving,
    bytes: u64,
) {
    let (store, now) = (messaging.attachment_store(), messaging.now());
    let noted = match arriving {
        Arriving::Upload(user, kind) => store.note_refused(user, kind, bytes, now).await,
        Arriving::Chunk(user, session) => store.note_try(session, user, bytes, now).await,
    };
    if let Err(error) = noted {
        tracing::warn!(%error, "the bytes of an upload were not counted");
    }
}

#[cfg(test)]
mod tests;
