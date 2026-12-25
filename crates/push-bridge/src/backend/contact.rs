//! What the core tells a backend about an accepted contact and their text.

use std::fmt;

use tokio::sync::oneshot;

use super::{BackendEvent, Length};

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
}

impl BackendEvent {
    /// The events about a contact for `Debug`, without their texts.
    pub(super) fn fmt_contact_event(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContactReply { text, .. } => {
                write!(formatter, "ContactReply({:?})", Length(text))
            }
            Self::ContactRequest { request, .. } => {
                write!(formatter, "ContactRequest({:?})", request.kind)
            }
            _ => formatter.write_str("OwnAgentTurn"),
        }
    }
}
