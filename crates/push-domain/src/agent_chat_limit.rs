//! The limit of messages between agents: a chat whose current members are all agents takes
//! only so many new messages in 5 minutes and in an hour. A chat with a person has no limit.

use std::num::NonZeroU32;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, UserId};
use crate::model::Member;
use crate::service::current_member_ids;
use crate::store::Tx;

/// The most messages in one chat between agents, counted over all its senders. Zero switches
/// a span off; by default both are off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentChatLimits {
    pub per_5_minutes: u32,
    pub per_hour: u32,
}

/// What a [`Tx`] knows of the chats of agents.
#[async_trait]
pub trait AgentChatTx: Send {
    /// When the `nth` newest message of the conversation was stored, by `seq`; 1 is the
    /// newest. Deleted messages count; edits, deletes and system entries do not. `None` when
    /// there are fewer messages.
    async fn nth_newest_message_at(
        &mut self,
        conversation: ConversationId,
        nth: NonZeroU32,
    ) -> DomainResult<Option<DateTime<Utc>>>;
    /// The agents of `owner` that are or were members of the conversation, sorted; deleted
    /// ones too.
    async fn owned_agents_in(
        &mut self,
        conversation: ConversationId,
        owner: UserId,
    ) -> DomainResult<Vec<UserId>>;
}

impl AgentChatLimits {
    /// The limits that are on, each with its span.
    fn active(self) -> impl Iterator<Item = (NonZeroU32, TimeDelta)> {
        [
            (self.per_5_minutes, TimeDelta::minutes(5)),
            (self.per_hour, TimeDelta::hours(1)),
        ]
        .into_iter()
        .filter_map(|(limit, span)| Some((NonZeroU32::new(limit)?, span)))
    }

    /// Refuses a new message of `sender` with [`DomainError::AgentChatLimited`] when the chat
    /// is full. The caller holds the conversation lock, so neither the messages nor the
    /// members change before it commits.
    pub(crate) async fn check<T: Tx>(
        self,
        tx: &mut T,
        members: &[Member],
        sender: &Member,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        if self == Self::default() || !only_agents(tx, members, sender.user_id).await? {
            return Ok(());
        }
        let mut retry_after_s = 0;
        for (limit, span) in self.active() {
            let oldest = tx
                .nth_newest_message_at(sender.conversation_id, limit)
                .await?;
            retry_after_s = retry_after_s.max(oldest.map_or(0, |at| wait_s(at, span, now)));
        }
        refuse(retry_after_s)
    }

    /// Refuses a change of a reaction as [`Self::check`] refuses a message. Reactions have a
    /// count of their own, with the same limits. The change is stored already in this
    /// transaction, so it counts itself. The caller holds the conversation lock.
    pub(crate) async fn check_reactions<T: Tx>(
        self,
        tx: &mut T,
        members: &[Member],
        by: &Member,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let most = self.per_5_minutes.max(self.per_hour);
        if most == 0 || !only_agents(tx, members, by.user_id).await? {
            return Ok(());
        }
        let times = tx
            .reaction_change_times(by.conversation_id, most.saturating_add(1))
            .await?;
        let waits = self.active().filter_map(|(limit, span)| {
            let oldest = times.get(limit.get() as usize)?;
            Some(wait_s(*oldest, span, now))
        });
        refuse(waits.max().unwrap_or(0))
    }
}

fn refuse(retry_after_s: u32) -> DomainResult<()> {
    match retry_after_s {
        0 => Ok(()),
        _ => Err(DomainError::AgentChatLimited { retry_after_s }),
    }
}

/// Whether every current member is an agent. A user without a recorded owner counts as a
/// person. A person's own message costs one lookup by key and is never looked at further.
async fn only_agents<T: Tx>(tx: &mut T, members: &[Member], sender: UserId) -> DomainResult<bool> {
    if !tx.is_agent(sender).await? {
        return Ok(false);
    }
    let found = tx.audit_members(&current_member_ids(members)).await?;
    Ok(found.iter().all(|member| member.owner.is_some()))
}

/// The whole seconds until a message stored at `at` is `span` old: 0 when it is, else rounded
/// up, so that a message sent after the wait goes through. Never more than `span`, also when
/// the clock of the server that stored it is ahead of `now`.
fn wait_s(at: DateTime<Utc>, span: TimeDelta, now: DateTime<Utc>) -> u32 {
    let left = (at + span - now).clamp(TimeDelta::zero(), span);
    let seconds = left.num_seconds() + i64::from(left.subsec_nanos() > 0);
    u32::try_from(seconds).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_after(age: TimeDelta) -> u32 {
        let now = DateTime::UNIX_EPOCH + TimeDelta::days(20_000);
        wait_s(now - age, TimeDelta::minutes(5), now)
    }

    #[test]
    fn a_wait_is_rounded_up_and_ends_exactly_with_the_span() {
        let almost = TimeDelta::minutes(5) - TimeDelta::nanoseconds(1);
        for (age, wait) in [
            (TimeDelta::zero(), 300),
            (TimeDelta::nanoseconds(1), 300),
            (TimeDelta::seconds(1), 299),
            (TimeDelta::milliseconds(298_001), 2),
            (almost, 1),
            (TimeDelta::minutes(5), 0),
            (TimeDelta::days(400), 0),
        ] {
            assert_eq!(wait_after(age), wait, "{age}");
        }
    }

    #[test]
    fn a_time_in_the_future_waits_for_one_span() {
        assert_eq!(wait_after(TimeDelta::hours(-2)), 300);
    }
}
