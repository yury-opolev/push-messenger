//! Whom a handle in the agent's words means. A message's check and the message itself both
//! ask here, so they read the handle alike.

use push_sdk::SdkError;
use tokio::time::Instant;

use crate::actions::{ActionCode, ActionResult, handle};
use crate::messenger::{Messenger, Peer};

mod handles;
pub(in crate::core) use handles::Handles;

/// The user with `handle`; `not_found` when there is none.
pub(in crate::core) async fn find<M: Messenger + ?Sized>(
    messenger: &M,
    handles: &Handles,
    text: &str,
) -> Result<Peer, ActionResult> {
    let found = find_since(messenger, handles, text).await;
    found.map(|(peer, _)| peer)
}

/// [`find`], with the time when the server said so: the server is asked only when this connection
/// does not know the handle. The agent of a session reads the list of sessions first. It says who is
/// one, and those are known for long.
pub(in crate::core) async fn find_since<M: Messenger + ?Sized>(
    messenger: &M,
    handles: &Handles,
    text: &str,
) -> Result<(Peer, Instant), ActionResult> {
    let Some(handle) = handle(text) else {
        return Err(ActionResult::new(
            ActionCode::NotFound,
            format!("not a handle: {text}"),
        ));
    };
    if let Some(known) = handles.get(&handle) {
        return Ok(known);
    }
    if let Some(known) = among_sessions(messenger, handles, &handle).await {
        return Ok(known);
    }
    let asked_at = Instant::now();
    let peer = messenger.lookup(&handle).await.map_err(|error| {
        let mut result = nothing_sent(&error);
        if result.code == ActionCode::NotFound {
            result.detail = format!("no user @{handle}");
        }
        result
    })?;
    handles.learn(&peer, asked_at);
    Ok((peer, asked_at))
}

/// The own session with `handle`, when the list may be read now and has it.
async fn among_sessions<M: Messenger + ?Sized>(
    messenger: &M,
    handles: &Handles,
    handle: &str,
) -> Option<(Peer, Instant)> {
    let owner = handles.owner_to_list()?;
    let asked_at = Instant::now();
    // Without the list the lookup answers.
    let sessions = messenger.other_sessions().await.ok()?;
    handles.listed(owner, &sessions, asked_at);
    handles.get(handle)
}

/// What the agent hears of `error`, which came instead of the answer to a change. Without an answer
/// the server may have made the change, and a second try would make it twice.
pub(in crate::core) fn not_done(error: &SdkError) -> ActionResult {
    let mut result = ActionResult::from_sdk(error);
    let is_unknown = matches!(
        error.code(),
        "timeout" | "disconnected" | "network" | "unavailable"
    );
    if is_unknown {
        result.detail = "the server did not answer, so it is not known whether this was done; \
                         look first or ask your owner, and do not just try again"
            .to_owned();
    }
    result
}

/// What the agent hears of `error`, which came before anything was sent. When the server cannot be
/// reached, it may try again: nothing is on its way.
pub(in crate::core) fn nothing_sent(error: &SdkError) -> ActionResult {
    let result = ActionResult::from_sdk(error);
    let is_away = result.code == ActionCode::Unavailable && error.code() != "not_available";
    if !is_away && *error != SdkError::Timeout {
        return result;
    }
    ActionResult::new(
        ActionCode::Unavailable,
        "the server cannot be reached, so nothing was sent; you may try again",
    )
}

#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;
