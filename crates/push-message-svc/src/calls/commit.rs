//! One write of a running call, and everything that follows from it.

use std::time::Instant;

use push_domain::calls::{CallRecord, Delivery, Outcome};
use push_domain::{Clock, Notifier, Store};
use tonic::Status;

use super::{Applied, CallService, Write, encode, redis_failed, ttl, unavailable, wire};

impl<S, C, N> CallService<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// Writes `outcome` over `before`, read at `version`, then publishes, audits and
    /// counts it. `Ok(false)` when another write came first: read again.
    pub(super) async fn commit(
        &self,
        before: &CallRecord,
        version: u64,
        outcome: Outcome,
        now: i64,
        received: Option<Instant>,
    ) -> Result<bool, Status> {
        if !outcome.changed {
            // Nothing to write; a repeated accept still re-sends its frame.
            if !outcome.deliveries.is_empty() {
                self.publish(before, outcome.deliveries, now).await;
            }
            return Ok(true);
        }
        let answering = outcome.record.as_ref().and_then(|next| next.callee_device);
        if !self.write(before, version, outcome.record, now).await? {
            return Ok(false);
        }
        self.publish(before, outcome.deliveries, now).await;
        if outcome.answered {
            if let Some(push) = &self.push {
                push.answered(before, answering, now);
            }
            self.metrics
                .call_answered(received.map(|at| at.elapsed()).unwrap_or_default());
        }
        if let Some(reason) = outcome.ended {
            self.ended(before, reason, now);
        }
        Ok(true)
    }

    /// Writes `next` over `before`, read at `version`. Without `next` the call is over: its
    /// record goes and both users are free. `Ok(false)` when another write came first.
    async fn write(
        &self,
        before: &CallRecord,
        version: u64,
        next: Option<CallRecord>,
        now: i64,
    ) -> Result<bool, Status> {
        let json;
        let write = match &next {
            Some(next) => {
                json = encode(next)?;
                Write {
                    call: before.call_id,
                    expected: Some(version),
                    record: Some(&json),
                    video: encode(&next.video)?,
                    ttl_ms: ttl(next, now),
                    due_ms: next.due_ms,
                    lock: vec![before.caller, before.callee],
                    release: Vec::new(),
                }
            }
            None => Write {
                call: before.call_id,
                expected: Some(version),
                record: None,
                video: String::new(),
                ttl_ms: 0,
                due_ms: 0,
                lock: Vec::new(),
                release: vec![before.caller, before.callee],
            },
        };
        match self.redis.apply(&write).await.map_err(redis_failed)? {
            Applied::Ok => Ok(true),
            Applied::Conflict => Ok(false),
            Applied::InCall | Applied::Busy | Applied::Exists => Err(unavailable()),
        }
    }

    /// Publishes the frames of `deliveries` in one pipeline. A failure is logged: the
    /// devices recover through `CallSync` and their own timers.
    pub(super) async fn publish(&self, record: &CallRecord, deliveries: Vec<Delivery>, now: i64) {
        let messages: Vec<(String, Vec<u8>)> = deliveries
            .into_iter()
            .map(|delivery| wire::signal(record, delivery, now))
            .collect();
        if let Err(error) = self.notifier.publish_raw(&messages).await {
            tracing::warn!(
                %error,
                count = messages.len(),
                "could not publish call frames; devices recover through CallSync"
            );
        }
    }
}
