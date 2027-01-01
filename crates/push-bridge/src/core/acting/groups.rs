//! The agent's groups: making one, and adding members.

use push_sdk::SdkError;

use super::super::recipient::{Handles, find, not_done};
use super::{Acted, refused};
use crate::actions::{ActionCode, ActionResult, group_name, parse_group};
use crate::messenger::{Messenger, Peer};
use crate::state::PendingKind;

/// Makes the group `name` with the `members`, which are handles.
pub(super) async fn create<M: Messenger + ?Sized>(
    (messenger, handles): (&M, &Handles),
    name: String,
    members: &[String],
) -> Result<Acted, ActionResult> {
    let mut peers = Vec::with_capacity(members.len());
    for member in members {
        peers.push(find(messenger, handles, member).await?);
    }
    let ids = peers.iter().map(|peer| peer.user_id).collect();
    Ok(match messenger.create_group(&name, ids).await {
        Ok(group) => Acted::Finished(
            ActionResult::done(format!("group \"{name}\" created ({})", group_name(group)))
                .with_conversation(group_name(group)),
        ),
        Err(error) => groups_refused((&error, handles), &peers, PendingKind::Group { name }),
    })
}

/// Adds the user with the handle `member` to the group that `group` names.
pub(super) async fn invite<M: Messenger + ?Sized>(
    (messenger, handles): (&M, &Handles),
    group: &str,
    member: &str,
) -> Result<Acted, ActionResult> {
    let Some(group) = parse_group(group) else {
        return Err(ActionResult::new(
            ActionCode::NotFound,
            format!("not a group: {group}"),
        ));
    };
    let peer = find(messenger, handles, member).await?;
    Ok(
        match messenger.add_members(group, vec![peer.user_id]).await {
            Ok(()) => Acted::Finished(
                ActionResult::done(format!("@{} added to {}", peer.handle, group_name(group)))
                    .with_conversation(group_name(group)),
            ),
            Err(error) => {
                let pending = PendingKind::Invite {
                    group: group_name(group),
                    handle: peer.handle.clone(),
                };
                groups_refused((&error, handles), &[peer], pending)
            }
        },
    )
}

/// [`refused`] for groups with these `members`: a server without groups says so.
fn groups_refused(
    (error, handles): (&SdkError, &Handles),
    members: &[Peer],
    pending: PendingKind,
) -> Acted {
    if error.code() == "not_available" {
        return Acted::Finished(ActionResult::new(
            ActionCode::Unavailable,
            "groups are not enabled on this server",
        ));
    }
    let result = not_done(error);
    for member in members {
        handles.refused(&member.handle, result.code);
    }
    refused(result, pending)
}
