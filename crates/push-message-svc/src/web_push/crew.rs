//! The limits for the work in the background, and its end at shutdown. Calls and messages have a
//! crew each, so that neither takes the room of the other.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::endpoint::PushService;

/// Requests at a time to one push service. Each has its own, so a slow one holds up no other.
const MAX_REQUESTS: usize = 32;
/// How long the work under way may take at shutdown. It is longer than one request can last.
const DRAIN: Duration = Duration::from_secs(8);

/// A number of places for work. Work without a place is left out.
pub(crate) struct Queue(Arc<Semaphore>);

/// A place in a queue. Dropping it makes room.
pub(crate) type Place = OwnedSemaphorePermit;

impl Queue {
    pub(crate) fn new(places: usize) -> Self {
        Self(Arc::new(Semaphore::new(places)))
    }

    /// A place, or nothing when the queue is full.
    pub(crate) fn place(&self) -> Option<Place> {
        Arc::clone(&self.0).try_acquire_owned().ok()
    }
}

pub(crate) struct Crew {
    requests: [Semaphore; PushService::COUNT],
    tasks: TaskTracker,
    stopping: CancellationToken,
}

impl Crew {
    pub(crate) fn new() -> Self {
        Self {
            requests: std::array::from_fn(|_| Semaphore::new(MAX_REQUESTS)),
            tasks: TaskTracker::new(),
            stopping: CancellationToken::new(),
        }
    }

    /// Runs `work` in the background. It keeps `place` until it is done.
    pub(crate) fn spawn(&self, place: Place, work: impl Future<Output = ()> + Send + 'static) {
        self.tasks.spawn(async move {
            work.await;
            drop(place);
        });
    }

    /// Waits for a turn to call `service`, not longer than until `deadline`.
    pub(crate) async fn turn(
        &self,
        service: PushService,
        deadline: Instant,
    ) -> Option<SemaphorePermit<'_>> {
        let turn = self.requests[service as usize].acquire();
        tokio::time::timeout_at(deadline, turn).await.ok()?.ok()
    }

    /// Waits before a second try; whether the service still runs then.
    pub(crate) async fn pause(&self, delay: Duration) -> bool {
        tokio::select! {
            () = self.stopping.cancelled() => false,
            () = tokio::time::sleep(delay) => true,
        }
    }

    /// Lets the work under way finish. No second tries from now on.
    pub(crate) async fn drain(&self) {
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

    #[test]
    fn a_queue_has_room_again_when_work_is_done() {
        let queue = Queue::new(1);
        let place = queue.place().unwrap();

        assert!(queue.place().is_none());
        drop(place);
        assert!(queue.place().is_some());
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
        let (working, place) = (Arc::clone(&crew), Queue::new(1).place().unwrap());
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
        crew.spawn(Queue::new(1).place().unwrap(), std::future::pending());
        let started = Instant::now();

        crew.drain().await;

        assert_eq!(started.elapsed(), DRAIN);
    }
}
