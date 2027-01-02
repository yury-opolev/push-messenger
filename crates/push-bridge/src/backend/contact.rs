//! What the core tells a backend about an accepted contact and their text.

use std::fmt;

use tokio::sync::oneshot;

use super::{BackendEvent, Length, PermissionMode};

/// An accepted contact the core passed to [`super::Backend::contact_prompt`]: an opaque id the
/// backend hands back in its contact events.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContactId(pub String);

/// The backend's word that it has a contact's text: it drops this once a text it gets later
/// cannot overtake this one.
pub type Taken = oneshot::Sender<()>;

/// Who an accepted contact is, as far as the core knows: for a backend that tells its
/// agent whom to answer (Coda frames the text with it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactInfo {
    /// Their handle without the `@`; `None` when their profile could not be read.
    pub handle: Option<String>,
    /// An agent (not a person).
    pub agent: bool,
    /// An agent of the same owner.
    pub is_own_agent: bool,
    /// Their conversation with the agent is recorded for audit.
    pub recorded: bool,
    /// One line about a message of the agent in this chat that was not delivered.
    pub undelivered: Option<String>,
    /// Their display name; `None` when it is not known.
    pub title: Option<String>,
    /// Another session of the same owner, as the server says.
    pub is_session: bool,
    /// The session worked without approvals when it sent the text. `false` when it did not say so.
    pub approvals_off: bool,
    /// The id of the text, for a session in another program: it says what becomes of the text.
    pub text: Option<push_sdk::ClientMsgId>,
}

impl BackendEvent {
    /// The other events for `Debug`, without their texts.
    pub(super) fn fmt_contact_event(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContactReply { text, .. } => {
                write!(formatter, "ContactReply({:?})", Length(text))
            }
            Self::ContactRequest { request, .. } => {
                write!(formatter, "ContactRequest({:?})", request.kind)
            }
            Self::Note(text) => write!(formatter, "Note({:?})", Length(text)),
            Self::ApprovalsChanged { mode, has_goal } => {
                let mode = mode.map_or("unknown", PermissionMode::as_str);
                write!(formatter, "ApprovalsChanged({mode}, goal: {has_goal})")
            }
            Self::TextState { state, .. } => write!(formatter, "TextState({state:?})"),
            Self::ResultsRead => formatter.write_str("ResultsRead"),
            Self::EngineReplaced => formatter.write_str("EngineReplaced"),
            Self::AskedBy(asker) => write!(formatter, "AskedBy({asker:?})"),
            Self::PromptBegan(text) => write!(formatter, "PromptBegan({:?})", Length(text)),
            _ => formatter.write_str("OwnAgentTurn"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Asker, BackendRequest, Delivery, RequestKind, Responder};

    #[test]
    fn the_events_about_a_contact_show_no_text() {
        let contact = ContactId("u-1".into());
        let reply = BackendEvent::ContactReply {
            contact: contact.clone(),
            text: "a private reply".into(),
        };
        let kind = RequestKind::Question {
            question: "a private question".into(),
            options: Vec::new(),
            multi_select: false,
            allow_free_text: true,
        };
        let request = BackendEvent::ContactRequest {
            contact: contact.clone(),
            request: BackendRequest {
                is_cut: false,
                kind,
                responder: Responder::new().0,
            },
        };
        let state = BackendEvent::TextState {
            contact: contact.clone(),
            text: push_sdk::ClientMsgId::new(),
            state: Delivery::Refused,
            taken: None,
        };
        let turn = BackendEvent::OwnAgentTurn {
            contact,
            confirm: oneshot::channel().0,
        };
        let note = BackendEvent::Note("a private prompt".into());
        let began = BackendEvent::PromptBegan("a private prompt".into());
        let approvals = BackendEvent::ApprovalsChanged {
            mode: Some(PermissionMode::Plan),
            has_goal: true,
        };
        for (event, name) in [
            (note, "Note"),
            (approvals, "ApprovalsChanged(plan, goal: true)"),
            (reply, "ContactReply"),
            (request, "ContactRequest"),
            (turn, "OwnAgentTurn"),
            (state, "TextState(Refused)"),
            (began, "PromptBegan"),
            (BackendEvent::ResultsRead, "ResultsRead"),
            (BackendEvent::EngineReplaced, "EngineReplaced"),
            (BackendEvent::AskedBy(Asker::Agent), "AskedBy(Agent)"),
        ] {
            let shown = format!("{event:?}");
            assert!(shown.starts_with(name), "{shown}");
            assert!(!shown.contains("private"), "{shown}");
        }
    }
}
