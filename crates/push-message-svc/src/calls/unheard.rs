//! Calls that ring no device and whose web pushes all failed for good.

use push_domain::calls::unreachable;
use push_domain::{Clock, Notifier, Store};
use tonic::Status;
use uuid::Uuid;

use super::{CallService, MAX_ATTEMPTS, decode, redis_failed, unavailable};

impl<S, C, N> CallService<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// The next call that nobody can hear. It never comes without web push.
    pub(super) async fn next_unheard(&self) -> Uuid {
        match &self.push {
            Some(push) => push.next_given_up().await,
            None => std::future::pending().await,
        }
    }

    /// Ends `call` as unreachable, unless a device connected meanwhile. If this fails, the call
    /// rings to its deadline.
    pub(super) async fn end_unheard(&self, call: Uuid) {
        if self.try_end_unheard(call).await.is_err() {
            tracing::warn!("a call that nobody can hear could not be ended early");
        }
    }

    async fn try_end_unheard(&self, call: Uuid) -> Result<(), Status> {
        for _ in 0..MAX_ATTEMPTS {
            let (stored, now) = self.redis.load(call).await.map_err(redis_failed)?;
            let Some((version, record)) = decode(call, stored) else {
                return Ok(());
            };
            let Some(outcome) = unreachable(&record, now) else {
                return Ok(());
            };
            if self.commit(&record, version, outcome, now, None).await? {
                return Ok(());
            }
        }
        Err(unavailable())
    }
}
