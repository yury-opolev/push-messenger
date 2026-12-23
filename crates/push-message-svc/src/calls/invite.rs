//! `CallInvite`: from the checks to a ringing call, or to an answer that it cannot ring.

use push_domain::calls::{CallRecord, CallState, Delivery, EndReason, start};
use push_domain::{Clock, DeviceId, DomainError, Notifier, Store, UserId};
use push_proto::internal::v1::CallReply;
use push_proto::v1;
use tonic::Status;
use uuid::Uuid;

use super::ending::CallEnd;
use super::{
    Applied, CallService, Write, decode, encode, in_call, redis_failed, ttl, unavailable, wire,
};
use crate::convert::{domain_error, invalid};

/// An invite that passed the checks: `caller` may call `callee`.
struct Attempt {
    call: Uuid,
    caller: UserId,
    /// The device that the caller calls from.
    device: DeviceId,
    callee: UserId,
    /// Whether the caller is an agent.
    by_agent: bool,
}

impl<S, C, N> CallService<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    pub(super) async fn invite(
        &self,
        caller: UserId,
        device: DeviceId,
        frame: v1::CallInvite,
    ) -> Result<CallReply, Status> {
        let invite = wire::invite(frame)?;
        let callee = invite.callee;
        if callee == caller {
            return Err(invalid("callee_user_id: a user cannot call themselves"));
        }
        // Before the permission: an agent's permission is stateful (a call grant or the
        // outgoing gate), so a resend must not be gated again.
        if self.repeated_invite(invite.call_id, caller, device).await? {
            return Ok(CallReply::default());
        }
        let attempt = Attempt {
            call: invite.call_id,
            caller,
            device,
            callee,
            by_agent: self.check_permission(caller, callee).await?,
        };
        let now = self.redis.now().await.map_err(redis_failed)?;
        let ringing = self
            .redis
            .live_devices(callee, now)
            .await
            .map_err(redis_failed)?;
        if ringing.is_empty() {
            return self.answer_without_device(&attempt, now).await;
        }
        self.ring(&attempt, invite.offer, ringing, now).await
    }

    /// Whether `call` is a ringing call of `device` of `caller`: an invite sent again
    /// (its reply was lost) is accepted without effect.
    async fn repeated_invite(
        &self,
        call: Uuid,
        caller: UserId,
        device: DeviceId,
    ) -> Result<bool, Status> {
        let (stored, _) = self.redis.load(call).await.map_err(redis_failed)?;
        Ok(decode(call, stored).is_some_and(|(_, record)| {
            record.caller == caller
                && record.caller_device == device
                && record.state == CallState::Ringing
        }))
    }

    /// Fails when `caller` may not call `callee`. Otherwise answers whether the caller is an
    /// agent.
    async fn check_permission(&self, caller: UserId, callee: UserId) -> Result<bool, Status> {
        self.messaging
            .call_permission(caller, callee)
            .await
            .map_err(|error| match error {
                DomainError::UnknownUser => domain_error(DomainError::NotContact),
                other => domain_error(other),
            })
    }

    /// Answers an invite that no device can ring for, as creating the call would: the caller's
    /// own call first, then busy.
    async fn answer_without_device(
        &self,
        attempt: &Attempt,
        now: i64,
    ) -> Result<CallReply, Status> {
        let current = self.redis.user_call(attempt.caller).await;
        if let Some(current) = current.map_err(redis_failed)? {
            let is_repeated = current == attempt.call
                && self
                    .repeated_invite(current, attempt.caller, attempt.device)
                    .await?;
            return if is_repeated {
                Ok(CallReply::default())
            } else {
                Err(in_call())
            };
        }
        let callee_call = self.redis.user_call(attempt.callee).await;
        let reason = match callee_call.map_err(redis_failed)? {
            Some(_) => EndReason::Busy,
            None => EndReason::Unreachable,
        };
        Ok(self.not_ringing(attempt, reason, now))
    }

    /// Creates the call and rings the devices in `ringing`. The list may be empty: a device that
    /// connects before the ring deadline joins the call.
    async fn ring(
        &self,
        attempt: &Attempt,
        offer: String,
        ringing: Vec<DeviceId>,
        now: i64,
    ) -> Result<CallReply, Status> {
        let (mut record, deliveries) = start(
            attempt.call,
            attempt.caller,
            attempt.device,
            attempt.callee,
            offer,
            ringing,
            now,
            &self.timing,
        );
        record.by_agent = attempt.by_agent;
        match self.create(&record, now).await? {
            Applied::Ok => {
                self.started(&record, deliveries, now).await;
                Ok(CallReply::default())
            }
            Applied::InCall => Err(in_call()),
            Applied::Busy => Ok(self.not_ringing(attempt, EndReason::Busy, now)),
            Applied::Exists => {
                if self
                    .repeated_invite(attempt.call, attempt.caller, attempt.device)
                    .await?
                {
                    Ok(CallReply::default())
                } else {
                    Err(invalid("call_id is already used"))
                }
            }
            Applied::Conflict => Err(unavailable()),
        }
    }

    /// Writes a new call and locks both users to it.
    async fn create(&self, record: &CallRecord, now: i64) -> Result<Applied, Status> {
        let json = encode(record)?;
        let write = Write {
            call: record.call_id,
            expected: None,
            record: Some(&json),
            ttl_ms: ttl(record, now),
            due_ms: record.due_ms,
            lock: vec![record.caller, record.callee],
            release: Vec::new(),
        };
        self.redis.apply(&write).await.map_err(redis_failed)
    }

    /// Everything that follows when a call was created and rings.
    async fn started(&self, record: &CallRecord, deliveries: Vec<Delivery>, now: i64) {
        self.publish(record, deliveries, now).await;
        tracing::info!(
            target: "security",
            event = "call.started",
            call_id = %record.call_id,
            caller = %record.caller.0,
            callee = %record.callee.0,
            "a call started ringing"
        );
        self.metrics.call_started();
    }

    /// An invite that cannot ring: answered `CallEnded` at once, audited as an end and
    /// written to the call history (the callee's only for `Busy`).
    fn not_ringing(&self, attempt: &Attempt, reason: EndReason, now: i64) -> CallReply {
        self.record_end(&CallEnd {
            call: attempt.call,
            caller: attempt.caller,
            callee: attempt.callee,
            created_ms: now,
            answered_ms: None,
            ended_ms: now,
            reason,
            by_agent: attempt.by_agent,
        });
        CallReply {
            ended: Some(wire::ended(attempt.call, reason, None)),
        }
    }
}
