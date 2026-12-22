//! The background tasks of attachments: the collection of expired uploads and, when scanning
//! is on, the scan worker.

use std::sync::Arc;

use push_domain::{Clock, Messaging, Notifier, Store};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::attachments::run_garbage_collection;
use crate::scan::ScanWorker;

/// Starts the tasks in `servers`; they end with `shutdown`.
pub(crate) fn spawn_attachment_tasks<S, C, N, E>(
    servers: &mut JoinSet<Result<(), E>>,
    messaging: &Arc<Messaging<S, C, N>>,
    scan: Option<ScanWorker<S, C, N>>,
    shutdown: &CancellationToken,
) where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
    E: Send + 'static,
{
    let (collecting, stop) = (Arc::clone(messaging), shutdown.clone());
    servers.spawn(async move {
        run_garbage_collection(collecting, stop).await;
        Ok(())
    });
    if let Some(worker) = scan {
        let stop = shutdown.clone();
        servers.spawn(async move {
            worker.run(stop).await;
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use push_domain::{AttachmentId, ByteStream, InMemoryStore, NoopNotifier, SystemClock};

    use super::*;
    use crate::attachment_bytes::AttachmentBytes;
    use crate::files_config::ScanConfig;
    use crate::scan::{Scanner, Verdict};

    struct Idle;

    #[async_trait]
    impl Scanner for Idle {
        async fn scan(&self, _id: AttachmentId, _body: ByteStream) -> Verdict {
            Verdict::Error
        }
    }

    async fn ended(servers: &mut JoinSet<Result<(), std::io::Error>>) -> bool {
        let wait = Duration::from_secs(5);
        let next = tokio::time::timeout(wait, servers.join_next()).await;
        matches!(next, Ok(Some(Ok(Ok(())))))
    }

    #[tokio::test]
    async fn the_collection_and_the_scan_worker_run_until_shutdown() {
        let store = InMemoryStore::default();
        let messaging = Arc::new(Messaging::new(store.clone(), SystemClock, NoopNotifier));
        let bytes =
            AttachmentBytes::new(Arc::new(store), None, None, 1 << 20, false, false).unwrap();
        let worker = ScanWorker::new(
            Arc::clone(&messaging),
            bytes,
            Arc::new(Idle),
            ScanConfig::default(),
        );
        let mut servers = JoinSet::new();
        let shutdown = CancellationToken::new();

        spawn_attachment_tasks(&mut servers, &messaging, Some(worker), &shutdown);
        shutdown.cancel();

        assert!(ended(&mut servers).await && ended(&mut servers).await);
        assert!(servers.is_empty());
    }

    #[tokio::test]
    async fn without_a_worker_only_the_collection_runs() {
        let messaging = Arc::new(Messaging::new(
            InMemoryStore::default(),
            SystemClock,
            NoopNotifier,
        ));
        let mut servers = JoinSet::new();
        let shutdown = CancellationToken::new();

        spawn_attachment_tasks(&mut servers, &messaging, None, &shutdown);
        shutdown.cancel();

        assert!(ended(&mut servers).await);
        assert!(servers.is_empty());
    }
}
