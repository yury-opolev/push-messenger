//! A user's public profile, as auth-svc says it.

use push_domain::UserId;
use serde::Deserialize;
use uuid::Uuid;

/// A user's public profile. A deleted account the user may see (a shared
/// conversation, contact or waiting request) is a tombstone: `deleted` is set, `display_name` is "Deleted
/// agent" or "Deleted account", `handle` is empty, `owner_user_id` is `None` and `kind`
/// is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub user_id: UserId,
    /// Empty for a deleted account.
    pub handle: String,
    pub display_name: String,
    /// `user` or `agent`.
    pub kind: String,
    pub owner_user_id: Option<UserId>,
    /// An agent's owner, as the owner's account says now: show "Chats with <agent> are
    /// visible to its owner, <owner>" (spec 2026-11-06 agent connections §7). `None` for
    /// people, tombstones and servers before agent connections.
    pub owner_display_name: Option<String>,
    pub owner_handle: Option<String>,
    /// The account was deleted: this is its tombstone.
    pub deleted: bool,
    /// The computer of the session whose agent this is. The server says it only to the owner and
    /// to the owner's other agents.
    pub computer_id: Option<Uuid>,
    /// Since when that computer is connected without a break. `None` while it is not connected,
    /// and from a server that does not say it.
    pub computer_connected_since_ms: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct ProfileBody {
    user_id: Uuid,
    handle: String,
    display_name: String,
    #[serde(default = "user_kind")]
    kind: String,
    owner_user_id: Option<Uuid>,
    /// Absent from servers before agent connections.
    #[serde(default)]
    owner_display_name: Option<String>,
    #[serde(default)]
    owner_handle: Option<String>,
    /// Absent from servers before tombstones.
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    computer_id: Option<Uuid>,
    #[serde(default)]
    computer_connected: bool,
    #[serde(default)]
    computer_connected_since: Option<String>,
}

fn user_kind() -> String {
    "user".to_owned()
}

impl From<ProfileBody> for Profile {
    fn from(body: ProfileBody) -> Self {
        let since = body.computer_connected_since;
        let since = since.filter(|_| body.computer_connected);
        Self {
            user_id: UserId(body.user_id),
            handle: body.handle,
            display_name: body.display_name,
            kind: body.kind,
            owner_user_id: body.owner_user_id.map(UserId),
            owner_display_name: body.owner_display_name,
            owner_handle: body.owner_handle,
            deleted: body.deleted,
            computer_id: body.computer_id,
            computer_connected_since_ms: since.as_deref().and_then(crate::auth::millis),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn agent_identity_and_nullable_owner_survive_profile_conversion() {
        let (user, owner) = (Uuid::new_v4(), Uuid::new_v4());
        let body: ProfileBody = serde_json::from_value(json!({
            "user_id":user, "handle":"my_agent", "display_name":"Agent",
            "kind":"agent", "owner_user_id":owner,
        }))
        .unwrap();
        let profile = Profile::from(body);
        assert_eq!(profile.kind, "agent");
        assert_eq!(profile.owner_user_id, Some(UserId(owner)));
        assert!(!profile.deleted);
    }

    #[test]
    fn an_agent_profile_names_its_owner_for_the_notice() {
        let (user, owner) = (Uuid::new_v4(), Uuid::new_v4());
        let body: ProfileBody = serde_json::from_value(json!({
            "user_id": user, "handle": "coda", "display_name": "Coda", "kind": "agent",
            "owner_user_id": owner, "owner_display_name": "Yuri", "owner_handle": "yuri",
            "deleted": false, "state": "active",
        }))
        .unwrap();
        let profile = Profile::from(body);
        assert_eq!(profile.owner_display_name.as_deref(), Some("Yuri"));
        assert_eq!(profile.owner_handle.as_deref(), Some("yuri"));
    }

    #[test]
    fn a_tombstone_parses_with_an_empty_handle_and_no_owner() {
        let user = Uuid::new_v4();
        let body: ProfileBody = serde_json::from_value(json!({
            "user_id": user, "handle": "", "display_name": "Deleted agent",
            "kind": "agent", "owner_user_id": null, "deleted": true, "state": "deleted",
        }))
        .unwrap();
        let profile = Profile::from(body);
        assert!(profile.deleted);
        assert_eq!(
            (
                profile.handle.as_str(),
                profile.display_name.as_str(),
                profile.kind.as_str()
            ),
            ("", "Deleted agent", "agent")
        );
        assert_eq!(profile.owner_user_id, None);
    }

    #[test]
    fn only_the_profile_of_a_session_names_a_computer() {
        let computer = Uuid::new_v4();
        let profile = |more: serde_json::Value| {
            let mut body = json!({
                "user_id": Uuid::new_v4(), "handle": "s-one", "display_name": "Cart",
                "kind": "agent", "owner_user_id": Uuid::new_v4(),
            });
            let fields = more.as_object().unwrap().clone();
            body.as_object_mut().unwrap().extend(fields);
            Profile::from(serde_json::from_value::<ProfileBody>(body).unwrap())
        };
        let session = profile(json!({ "computer_id": computer, "computer_name": "Desk" }));
        assert_eq!(session.computer_id, Some(computer));
        assert_eq!(profile(json!({})).computer_id, None);
        // A server from before that field, and a computer that is not connected, say nothing.
        assert_eq!(session.computer_connected_since_ms, None);
        let since = "1970-01-01T00:00:02.500000+00:00";
        for (is_connected, expected) in [(true, Some(2_500)), (false, None)] {
            let session = profile(json!({
                "computer_id": computer, "computer_connected": is_connected,
                "computer_connected_since": since,
            }));
            assert_eq!(session.computer_connected_since_ms, expected);
        }
    }
}
