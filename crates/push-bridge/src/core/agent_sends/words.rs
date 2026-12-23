//! Whom a message of the agent goes to, and what the agent and the owner read when it was
//! not delivered.

use push_sdk::{ConversationId, SdkError};

use super::parts::Tally;
use crate::actions::{ActionCode, ActionResult, group_name};

/// Whom a message goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::core) struct SentTo {
    pub(in crate::core) conversation: ConversationId,
    pub(in crate::core) kind: Kind,
    /// Of an agent or a person, without the `@`; empty when it is not known.
    pub(in crate::core) handle: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum Kind {
    Owner,
    Person,
    Agent,
    Group,
}

impl SentTo {
    pub(in crate::core) fn owner(conversation: ConversationId) -> Self {
        Self {
            conversation,
            kind: Kind::Owner,
            handle: String::new(),
        }
    }

    pub(in crate::core) fn group(conversation: ConversationId) -> Self {
        Self {
            conversation,
            kind: Kind::Group,
            handle: String::new(),
        }
    }

    pub(in crate::core) fn user(
        conversation: ConversationId,
        handle: String,
        is_agent: bool,
    ) -> Self {
        let kind = if is_agent { Kind::Agent } else { Kind::Person };
        Self {
            conversation,
            kind,
            handle,
        }
    }

    /// As the agent's results name it.
    pub(in crate::core) fn name(&self) -> String {
        match self.kind {
            Kind::Owner => "the owner".to_owned(),
            Kind::Group => group_name(self.conversation),
            _ if self.handle.is_empty() => "a contact".to_owned(),
            _ => format!("@{}", self.handle),
        }
    }

    /// The result `result` of a message to it, with its conversation.
    pub(in crate::core) fn result(&self, result: ActionResult) -> ActionResult {
        result.with_conversation(match self.kind {
            Kind::Group => group_name(self.conversation),
            _ => self.conversation.to_string(),
        })
    }

    /// The server limits only agents among themselves.
    fn is_between_agents(&self) -> bool {
        matches!(self.kind, Kind::Agent | Kind::Group)
    }
}

/// Why a message did not go out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::core) struct Refusal {
    /// What a waiting tool answers.
    pub(in crate::core) result: ActionResult,
    pub(in crate::core) reason: String,
    /// Why another part of the message was refused, when that differs.
    other: Option<String>,
    /// What became of the parts, when only some were refused.
    pub(super) parts: Option<Tally>,
}

impl Refusal {
    /// `result`, a failure whose detail is the reason.
    pub(in crate::core) fn before_queueing(result: ActionResult) -> Self {
        let reason = result.detail.trim_end_matches('.').to_owned();
        Self {
            result,
            reason,
            other: None,
            parts: None,
        }
    }

    /// The server refused a message to `to` for good.
    pub(in crate::core) fn by_server(error: &SdkError, to: &SentTo) -> Self {
        let mut result = to.result(ActionResult::from_sdk(error));
        let reason = match result.code {
            // The owner decides: that is no refusal, and has words of its own.
            ActionCode::WaitingForOwner => return Self::before_queueing(result),
            ActionCode::RateLimited if to.is_between_agents() => {
                "too many messages between agents in this chat".to_owned()
            }
            ActionCode::RateLimited => "too many messages in this chat".to_owned(),
            _ => result.detail.trim_end_matches('.').to_owned(),
        };
        let mut detail = format!("Not sent: {reason}. It is not queued.");
        if result.code == ActionCode::RateLimited {
            let when = again(result.retry_after_s);
            detail.push_str(&format!(
                " Try again {when}. If it is not needed, end your turn."
            ));
        }
        result.detail = detail;
        Self {
            result,
            reason,
            other: None,
            parts: None,
        }
    }

    /// It is about some parts of the message only: `parts` says which.
    pub(super) fn of_parts(mut self, parts: Tally) -> Self {
        let advice = if self.is_limit() {
            format!(
                "Try again {}, and only with what did not go out. If it is not needed, end \
                 your turn.",
                again(self.result.retry_after_s)
            )
        } else {
            ONLY_MISSING.to_owned()
        };
        self.result.detail = format!(
            "Not all of it was sent: {}. {} {NOT_WHOLE} {advice}",
            self.reason, parts.in_words
        );
        self.parts = Some(parts);
        self
    }

    /// It is a limit and `other` is not, or a longer one.
    pub(super) fn is_stricter_than(&self, other: &Self) -> bool {
        let strictness = |refusal: &Self| (refusal.is_limit(), refusal.result.retry_after_s);
        self.is_limit() && strictness(self) > strictness(other)
    }

    /// Another part was refused as `other`: its reason is named too, once.
    pub(super) fn beside(mut self, other: &Self) -> Self {
        let named = self.other.take().or_else(|| other.other.clone());
        let is_new = other.reason != self.reason;
        self.other = named.or_else(|| is_new.then(|| other.reason.clone()));
        self
    }

    /// It is told now: the reason of another part joins its own.
    pub(super) fn with_other_reason(mut self) -> Self {
        if let Some(other) = self.other.take() {
            let both = format!("{}; another part: {other}", self.reason);
            self.result.detail = self.result.detail.replacen(&self.reason, &both, 1);
            self.reason = both;
        }
        self
    }

    pub(in crate::core) fn is_limit(&self) -> bool {
        self.result.code == ActionCode::RateLimited
    }

    /// The owner's note about messages to `to`.
    pub(in crate::core) fn note(&self, to: &SentTo) -> String {
        let name = match to.kind {
            Kind::Owner => "you".to_owned(),
            _ => to.name(),
        };
        if !self.is_limit() {
            let reason = &self.reason;
            return match &self.parts {
                Some(parts) => format!(
                    "My last message to {name} went out only in part: {reason}. {}",
                    parts.in_numbers
                ),
                None => format!("My last message to {name} was not delivered: {reason}."),
            };
        }
        let what = match to.kind {
            Kind::Group => "Too many messages in a group of agents.".to_owned(),
            Kind::Agent => format!("Too many messages between me and {name}."),
            _ => format!("Too many messages to {name}."),
        };
        let when = match self.result.retry_after_s {
            Some(wait) => format!("in {}", counted(wait.div_ceil(60).max(1), "minute")),
            None => "later".to_owned(),
        };
        format!("{what} Some were not sent. Sending works again {when}.")
    }
}

const NOT_WHOLE: &str = "Do not send the whole message again.";
const ONLY_MISSING: &str = "If it is still needed, send only what did not go out.";

/// When to send again, for the agent.
fn again(wait: Option<u32>) -> String {
    match wait {
        Some(wait) => format!("in {}, not before", counted(wait, "second")),
        None => "later".to_owned(),
    }
}

/// "1 minute", "2 minutes".
fn counted(number: u32, unit: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {unit}{plural}")
}

/// The line the agent reads before the next text of a chat. `is_last`: no later message
/// went through.
pub(in crate::core) fn line(refusal: &Refusal, is_last: bool) -> String {
    let which = if is_last {
        "Your last message"
    } else {
        "An earlier message of yours"
    };
    let reason = &refusal.reason;
    match &refusal.parts {
        Some(parts) => format!(
            "[{which} in this chat went out only in part: {reason}. {} {NOT_WHOLE} \
             {ONLY_MISSING}]",
            parts.in_words
        ),
        None => format!("[{which} in this chat was not delivered: {reason}. It is not queued.]"),
    }
}

/// The server has not said yet what it does with a message to `to`.
pub(in crate::core) fn queued(to: &SentTo, progress: Option<String>) -> ActionResult {
    to.result(ActionResult::new(
        ActionCode::Queued,
        format!(
            "Queued, not confirmed yet: the server has not answered, so the message to {} is \
             still on its way.{} Do not send it again.",
            to.name(),
            after_space(progress)
        ),
    ))
}

/// The bridge stops before the server said what it does with a message to `to`.
pub(in crate::core) fn unknown(to: &SentTo, progress: Option<String>) -> ActionResult {
    to.result(ActionResult::new(
        ActionCode::Unavailable,
        format!(
            "The bridge stopped before the server confirmed the message to {}. It is not known \
             whether it was sent.{}",
            to.name(),
            after_space(progress)
        ),
    ))
}

fn after_space(sentence: Option<String>) -> String {
    sentence.map_or_else(String::new, |sentence| format!(" {sentence}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messenger::server_error;

    fn limited(retry_after_s: u32) -> SdkError {
        SdkError::Server {
            code: "rate_limited".into(),
            message: String::new(),
            retryable: false,
            retry_after_s: Some(retry_after_s),
            action_id: None,
        }
    }

    #[test]
    fn the_wait_is_in_seconds_for_the_agent_and_in_minutes_for_the_owner() {
        let helper = SentTo::user(ConversationId::new(), "helper".into(), true);
        for (wait, seconds, minutes) in [
            (0, "in 0 seconds", "in 1 minute."),
            (1, "in 1 second,", "in 1 minute."),
            (60, "in 60 seconds", "in 1 minute."),
            (61, "in 61 seconds", "in 2 minutes."),
        ] {
            let refusal = Refusal::by_server(&limited(wait), &helper);
            let detail = &refusal.result.detail;
            assert!(detail.contains(seconds), "{detail}");
            let note = refusal.note(&helper);
            assert!(note.ends_with(minutes), "{note}");
        }
    }

    #[test]
    fn only_agents_among_themselves_are_said_to_be_agents() {
        let bob = SentTo::user(ConversationId::new(), "bob".into(), false);
        let refusal = Refusal::by_server(&limited(5), &bob);
        assert_eq!(refusal.reason, "too many messages in this chat");
        assert!(refusal.note(&bob).starts_with("Too many messages to @bob."));
    }

    #[test]
    fn whom_nobody_can_name_is_a_contact_and_the_owner_is_you() {
        let refusal = |to: &SentTo| Refusal::by_server(&server_error("blocked"), to).note(to);
        let nobody = SentTo::user(ConversationId::new(), String::new(), false);
        assert!(refusal(&nobody).starts_with("My last message to a contact was"));
        let owner = SentTo::owner(ConversationId::new());
        assert!(refusal(&owner).starts_with("My last message to you was"));
        assert_eq!(owner.name(), "the owner");
    }
}
