//! Whom a handle in the agent's words means. A message's check and the message itself both
//! ask here, so they read the handle alike.

use crate::actions::{ActionCode, ActionResult, handle};
use crate::messenger::{Messenger, Peer};

/// The user with `handle`; `not_found` when there is none.
pub(in crate::core) async fn find<M: Messenger + ?Sized>(
    messenger: &M,
    text: &str,
) -> Result<Peer, ActionResult> {
    let Some(handle) = handle(text) else {
        return Err(ActionResult::new(
            ActionCode::NotFound,
            format!("not a handle: {text}"),
        ));
    };
    messenger.lookup(&handle).await.map_err(|error| {
        let mut result = ActionResult::from_sdk(&error);
        if result.code == ActionCode::NotFound {
            result.detail = format!("no user @{handle}");
        }
        result
    })
}

#[cfg(test)]
mod tests;
