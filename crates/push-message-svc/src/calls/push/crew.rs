//! The limits for the work in the background, and its end at shutdown.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::web_push::endpoint::PushService;

/// Calls whose ring pushes are waiting or on their way.
const MAX_RINGS: usize = 256;
/// Ends that are waiting or on their way. More than rings, so a flood of calls leaves room for
/// the ends of the calls before it.
const MAX_ENDS: usize = 1024;
/// Requests at a time to one push service. Each has its own, so a slow one holds up no other.
const MAX_REQUESTS: usize = 32;
/// How long the work under way may take at shutdown. It is longer than one request can last.
const DRAIN: Duration = Duration::from_secs(8);

/// A place in the queue. Dropping it makes room.
pub(super) type Place = OwnedSemaphorePermit;

pub(super) struct Crew {
    rings: Arc<Semaphore>,
    ends: Arc<Semaphore>,
    requests: [Semaphore; PushService::COUNT],
    tasks: TaskTracker,
    stopping: CancellationToken,
}

impl Crew {
    pub(super) fn new() -> Self {
        Self {
            rings: Arc::new(Semaphore::new(MAX_RINGS)),
            ends: Arc::new(Semaphore::new(MAX_ENDS)),
            requests: std::array::from_fn(|_| Semaphore::new(MAX_REQUESTS)),
            tasks: TaskTracker::new(),
            stopping: CancellationToken::new(),
        }
    }

    /// A place for the ring pushes of one call, or nothing when the queue is full.
    pub(super) fn ring_place(&self) -> Option<Place> {
        Arc::clone(&self.rings).try_acquire_owned().ok()
    }

    /// A place for the end pushes of one call, or nothing when the queue is full.
    pub(super) fn end_place(&self) -> Option<Place> {
        Arc::clone(&self.ends).try_acquire_owned().ok()
    }

    /// Runs `work` in the background. It keeps `place` until it is done.
    pub(super) fn spawn(&self, place: Place, work: impl Future<Output = ()> + Send + 'static) {
        self.tasks.spawn(async move {
            work.await;
            drop(place);
        });
    }

    /// Waits for a turn to call `service`, not longer than until `deadline`.
    pub(super) async fn turn(
        &self,
        service: PushService,
        deadline: Instant,
    ) -> Option<SemaphorePermit<'_>> {
        let turn = self.requests[service as usize].acquire();
        tokio::time::timeout_at(deadline, turn).await.ok()?.ok()
    }

    /// Waits before a second try; whether the service still runs then.
    pub(super) async fn pause(&self, delay: Duration) -> bool {
        tokio::select! {
            () = self.stopping.cancelled() => false,
            () = tokio::time::sleep(delay) => true,
        }
    }

    /// Lets the work under way finish. No second tries from now on.
    pub(super) async fn drain(&self) {
        self.stopping.cancel();
        self.tasks.close();
        if tokio::time::timeout(DRAIN, self.tasks.wait())
            .await
            .is_err()
        {
            tracing::warn!(
                left = self.tasks.len(),
                "some web pushes were cut off at shutdown"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_full_queue_of_rings_leaves_room_for_ends() {
        let crew = Crew::new();
        let mut places: Vec<_> = (0..MAX_RINGS).map(|_| crew.ring_place().unwrap()).collect();

        assert!(crew.ring_place().is_none());
        assert!(crew.end_place().is_some());
        places.pop();
        assert!(crew.ring_place().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_service_holds_up_no_other() {
        let crew = Crew::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut turns = Vec::new();
        for _ in 0..MAX_REQUESTS {
            turns.push(crew.turn(PushService::Google, deadline).await.unwrap());
        }

        assert!(crew.turn(PushService::Google, deadline).await.is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(crew.turn(PushService::Mozilla, deadline).await.is_some());
        drop(turns);
        assert!(crew.turn(PushService::Google, deadline).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_waits_for_the_work_but_not_for_a_second_try() {
        let crew = Arc::new(Crew::new());
        let (working, place) = (Arc::clone(&crew), crew.end_place().unwrap());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        crew.spawn(place, async move {
            let may_try_again = working.pause(Duration::from_secs(3600)).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            sender.send(may_try_again).unwrap();
        });

        crew.drain().await;

        assert_eq!(receiver.await, Ok(false));
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_does_not_wait_for_ever() {
        let crew = Crew::new();
        crew.spawn(crew.ring_place().unwrap(), std::future::pending());
        let started = Instant::now();

        crew.drain().await;

        assert_eq!(started.elapsed(), DRAIN);
    }
}
