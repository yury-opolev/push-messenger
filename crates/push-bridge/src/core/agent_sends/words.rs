//! Whom a message of the agent goes to, and what the agent and the owner read when it was
//! not delivered.

use push_sdk::{ConversationId, SdkError};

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
}

impl Refusal {
    /// `result`, a failure whose detail is the reason.
    pub(in crate::core) fn before_queueing(result: ActionResult) -> Self {
        let reason = result.detail.clone();
        Self { result, reason }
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
            let when = match result.retry_after_s {
                Some(wait) => format!("in {}, not before", counted(wait, "second")),
                None => "later".to_owned(),
            };
            detail.push_str(&format!(
                " Try again {when}. If it is not needed, end your turn."
            ));
        }
        result.detail = detail;
        Self { result, reason }
    }

    /// Other parts of the same message were not refused.
    pub(in crate::core) fn of_one_part(mut self) -> Self {
        self.result.detail = format!(
            "One part was refused, the others were not. {}",
            self.result.detail
        );
        self.reason = format!("one part was refused, the others were not: {}", self.reason);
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
            return format!("My last message to {name} was not delivered: {reason}.");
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

/// "1 minute", "2 minutes".
fn counted(number: u32, unit: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {unit}{plural}")
}

/// The line the agent reads before the next text of a chat. `is_last`: no later message
/// went through.
pub(in crate::core) fn line(reason: &str, is_last: bool) -> String {
    let which = if is_last {
        "Your last message"
    } else {
        "An earlier message of yours"
    };
    format!("[{which} in this chat was not delivered: {reason}. It is not queued.]")
}

/// The server has not said yet what it does with a message to `to`.
pub(in crate::core) fn queued(to: &SentTo) -> ActionResult {
    to.result(ActionResult::new(
        ActionCode::Queued,
        format!(
            "Queued, not confirmed yet: the server has not answered, so the message to {} is \
             still on its way. Do not send it again.",
            to.name()
        ),
    ))
}

/// The bridge stops before the server said what it does with a message to `to`.
pub(in crate::core) fn unknown(to: &SentTo) -> ActionResult {
    to.result(ActionResult::new(
        ActionCode::Unavailable,
        format!(
            "The bridge stopped before the server confirmed the message to {}. It is not known \
             whether it was sent.",
            to.name()
        ),
    ))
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
