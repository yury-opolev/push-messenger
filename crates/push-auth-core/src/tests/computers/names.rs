//! Who sees on which computer a session runs.

use serde_json::Value;

use super::life::{Desk, desk};
use super::*;
use crate::computers::names::shown_profiles;

const SID: &str = "0123456789abcdef";

fn computer_of(users: &[Value]) -> (&Value, &Value) {
    (&users[0]["computer_id"], &users[0]["computer_name"])
}

#[tokio::test]
async fn only_the_owner_and_the_owners_agents_see_the_computer() {
    let desk = desk().await;
    let other = person(&desk.world, &desk.auth, "other").await;
    let open = async |sid: &str| {
        let token = session_note(&desk.key, sid);
        desk.auth.open_session(&token, "Fix").await.unwrap().user_id
    };
    let (session, sibling) = (open(SID).await, open("fedcba9876543210").await);

    for viewer in [desk.owner.user_id, sibling, session] {
        let users = shown_profiles(&desk.auth, viewer, &[session])
            .await
            .unwrap();
        let expected = (&json!(desk.computer), &json!("Desk"));
        assert_eq!(computer_of(&users), expected);
    }
    let users = shown_profiles(&desk.auth, other.user_id, &[session])
        .await
        .unwrap();
    assert_eq!(users[0]["kind"], "agent");
    let fields = users[0].as_object().unwrap();
    assert!(!fields.contains_key("computer_id") && !fields.contains_key("computer_name"));

    // Nobody else has the fields, so an ordinary profile is as it was.
    let users = shown_profiles(&desk.auth, desk.owner.user_id, &[desk.owner.user_id])
        .await
        .unwrap();
    assert!(!users[0].as_object().unwrap().contains_key("computer_id"));
}

/// Whether the computer of `session` is connected, and since when, as `viewer` sees it.
pub(super) async fn connection(desk: &Desk, viewer: Uuid, session: Uuid) -> (Value, Value) {
    let users = shown_profiles(&desk.auth, viewer, &[session])
        .await
        .unwrap();
    assert_eq!(users[0]["computer_name"], "Desk", "the name stays");
    let shown = |field: &str| users[0][field].clone();
    (
        shown("computer_connected"),
        shown("computer_connected_since"),
    )
}

#[tokio::test]
async fn the_profile_says_whether_the_computer_is_connected_and_since_when() {
    let desk = desk().await;
    let sibling = desk.open("fedcba9876543210").await.unwrap().user_id;
    let session = desk.open(SID).await.unwrap().user_id;
    let (is_connected, first) = connection(&desk, sibling, session).await;
    assert_eq!(is_connected, true);
    let first = first.as_str().expect("a time").to_owned();
    let gone = (json!(false), Value::Null);

    desk.disconnect_itself().await.unwrap();
    assert_eq!(connection(&desk, sibling, session).await, gone);
    desk.reconnect().await;
    let (is_connected, again) = connection(&desk, sibling, session).await;
    let time = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap();
    assert_eq!(is_connected, true);
    let again = again.as_str().unwrap().to_owned();
    assert!(time(&again) > time(&first), "{again} after {first}");

    // Connecting a connected computer is no break.
    desk.reconnect().await;
    let same = connection(&desk, desk.owner.user_id, session).await;
    assert_eq!(same, (json!(true), json!(again)));

    desk.stay_away(30).await;
    assert_eq!(connection(&desk, sibling, session).await, gone);
    desk.stay_away(0).await;
    assert_eq!(connection(&desk, sibling, session).await, same);
    desk.leave_unused(90).await;
    assert_eq!(connection(&desk, sibling, session).await, gone);
    desk.auth.end_unused_computers().await.unwrap();
    assert_eq!(connection(&desk, sibling, session).await, gone);
    desk.reconnect().await;
    let (is_connected, since) = connection(&desk, sibling, session).await;
    assert_eq!(is_connected, true);
    assert!(
        time(since.as_str().unwrap()) > time(&again),
        "after the sweep"
    );
    desk.execute("UPDATE auth.user_account SET disabled_at = now() WHERE kind = 'user'")
        .await;
    assert_eq!(connection(&desk, sibling, session).await, gone);
}

#[tokio::test]
async fn nobody_else_sees_whether_a_computer_is_connected() {
    let desk = desk().await;
    let other = person(&desk.world, &desk.auth, "other").await;
    let session = desk.open(SID).await.unwrap().user_id;
    let users = shown_profiles(&desk.auth, other.user_id, &[session])
        .await
        .unwrap();
    let fields = users[0].as_object().unwrap();
    assert!(
        !fields.keys().any(|name| name.starts_with("computer")),
        "{fields:?}"
    );
}
