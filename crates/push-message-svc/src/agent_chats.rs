//! Sends, with an eye on the limit between agents: each refused message or reaction is counted
//! and logged here, never with its content.

use std::sync::atomic::{AtomicU64, Ordering};

use push_domain::{
    Clock, ConversationId, DomainError, Messaging, Notifier, SendMessage, SendReceipt, Store,
};
use tonic::Status;

use crate::convert::domain_error;

/// The messages and reactions between agents that this process refused since it started.
static LIMITED: AtomicU64 = AtomicU64::new(0);

/// The counter of these refusals in the Prometheus text format, for `/metrics`.
pub(crate) fn render_metrics() -> String {
    let name = "push_agent_chat_limited_total";
    format!(
        "# HELP {name} Messages and reactions between agents refused because the chat had too many.\n# TYPE {name} counter\n{name} {}\n",
        LIMITED.load(Ordering::Relaxed)
    )
}

/// Appends the message, or answers with the status of the refusal.
pub(crate) async fn send<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    command: SendMessage,
) -> Result<SendReceipt, Status> {
    let conversation = command.conversation;
    messaging.send_message(command).await.map_err(|error| {
        note(conversation, &error);
        domain_error(error)
    })
}

/// Counts and logs `error` when it is the limit between agents.
pub(crate) fn note(conversation: ConversationId, error: &DomainError) {
    if let DomainError::AgentChatLimited { retry_after_s } = error {
        LIMITED.fetch_add(1, Ordering::Relaxed);
        tracing::info!(
            event = "agent.chat.limited",
            conversation = %conversation.0,
            retry_after_s,
            "a message or reaction between agents was refused: too many in this chat"
        );
    }
}

#[cfg(test)]
pub(crate) mod tests;
