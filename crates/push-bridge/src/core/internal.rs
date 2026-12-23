//! What comes back to the core from the work it does not wait for.

use std::path::PathBuf;

use push_sdk::{AgentSettings, CallId, ConversationId, OutgoingAction, SdkError};
use tokio::sync::oneshot;

use super::{Input, acting, placing};
use crate::actions::ActionResult;
use crate::backend::{BackendCommand, BackendError, CommandReply, Prepared};
use crate::state::PendingAction;
use crate::voice::{phone::Line, session::SessionEvent};

/// Results of backend calls the core does not wait for.
pub(super) enum Internal {
    Prompted {
        input: Input,
        attempt: u32,
        result: Result<(), BackendError>,
    },
    /// The pause before prompting `input` again is over.
    Retry { input: Input, attempt: u32 },
    /// The owner's images were downloaded (or not): `input` goes to the backend in its
    /// turn (download `id`).
    Downloaded { id: u64, input: Input },
    Commanded {
        command: BackendCommand,
        /// The folder and session the command ran in.
        folder: PathBuf,
        session: Option<String>,
        result: Result<CommandReply, BackendError>,
    },
    /// `prepare_restart` answered for the pause with this id.
    Prepared {
        pause: u64,
        result: Result<Prepared, BackendError>,
    },
    /// The phone answered (or failed to answer) the owner's call.
    Answered {
        call_id: CallId,
        result: Result<Line, SdkError>,
    },
    /// The pipeline of call `call_id` reported `event`.
    Voice {
        call_id: CallId,
        event: SessionEvent,
    },
    /// The phone placed (or failed to place) the call to the owner.
    Dialed { result: Result<Line, SdkError> },
    /// What was done for a contact in the background.
    Contact(placing::ContactDone),
    /// The server answered the backend's action `kind`; the core finishes it.
    Acted {
        note: crate::trail::ActionNote,
        reply: oneshot::Sender<ActionResult>,
        acted: acting::Acted,
    },
    /// The chat of an approved waiting message was opened (or not).
    ApprovedChat {
        pending: PendingAction,
        result: Result<ConversationId, SdkError>,
    },
    /// The agent's actions, listed to settle those decided while the bridge was away.
    Reconciled {
        result: Result<Vec<OutgoingAction>, SdkError>,
    },
    /// The agent's settings, read again after a reconnect.
    Settings {
        result: Result<AgentSettings, SdkError>,
    },
}
