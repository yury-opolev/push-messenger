//! The end of a call: audit, metrics and the call history.

use push_domain::calls::{CallRecord, CallState, EndReason, MediaKind, ended_rows, rows_of_kind};
use push_domain::{Clock, Notifier, Store, UserId};
use uuid::Uuid;

use super::CallService;

/// What is written down about a call that is over. Times are in milliseconds of Redis' clock.
pub(super) struct CallEnd {
    pub(super) call: Uuid,
    pub(super) caller: UserId,
    pub(super) callee: UserId,
    pub(super) created_ms: i64,
    /// Set for a call that was answered.
    pub(super) answered_ms: Option<i64>,
    pub(super) ended_ms: i64,
    pub(super) reason: EndReason,
    /// Whether the caller is an agent.
    pub(super) by_agent: bool,
    pub(super) media: MediaKind,
}

impl CallEnd {
    fn duration_s(&self) -> i64 {
        self.answered_ms
            .map_or(0, |answered| (self.ended_ms - answered).max(0) / 1000)
    }

    fn audit(&self) {
        tracing::info!(
            target: "security",
            event = "call.ended",
            call_id = %self.call,
            caller = %self.caller.0,
            callee = %self.callee.0,
            reason = self.reason.as_str(),
            duration_s = self.duration_s(),
            answered = self.answered_ms.is_some(),
            "a call ended"
        );
    }
}

impl<S, C, N> CallService<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// Everything that follows when a call that rang is over. Only [`CallService::commit`]
    /// calls this, once for each call and after its frames are out.
    pub(super) fn ended(&self, record: &CallRecord, reason: EndReason, now: i64) {
        // Whoever was pushed heard of an answered call when it was answered.
        if let Some(push) = &self.push
            && record.state == CallState::Ringing
        {
            push.ended(record, reason, now);
        }
        self.record_end(&CallEnd {
            call: record.call_id,
            caller: record.caller,
            callee: record.callee,
            created_ms: record.created_ms,
            answered_ms: record.answered_ms,
            ended_ms: now,
            reason,
            by_agent: record.by_agent,
            media: record.video.kind(),
        });
    }

    /// Audits and counts an end and writes it to the call history. An invite that never rang
    /// ends here too.
    pub(super) fn record_end(&self, end: &CallEnd) {
        end.audit();
        self.metrics.call_ended(end.reason);
        let rows = ended_rows(
            end.call,
            end.caller,
            end.callee,
            end.created_ms,
            end.answered_ms,
            end.ended_ms,
            end.reason,
            end.by_agent,
        );
        let rows = rows_of_kind(rows, end.media);
        self.history
            .record_in_background(end.call, rows, end.ended_ms);
    }
}

#[cfg(test)]
mod tests;
