//! Who sees on which computer a session runs.

use serde_json::Value;

use super::life::desk;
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
