use push_sdk::SdkError;

use super::*;
use crate::messenger::{Call, TestMessenger};

fn lookups(messenger: &TestMessenger) -> Vec<String> {
    let calls = messenger.calls().into_iter();
    calls
        .filter_map(|call| match call {
            Call::Lookup { handle } => Some(handle),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_handle_is_looked_up_without_its_sign_and_spaces() {
    let (messenger, _events) = TestMessenger::new();
    let bob = messenger.add_user("bob", false);
    let found = find(messenger.as_ref(), &Handles::default(), " @bob ")
        .await
        .unwrap();
    assert_eq!(found.user_id, bob);
    assert_eq!(lookups(&messenger), ["bob"]);
}

#[tokio::test]
async fn what_cannot_be_a_handle_is_refused_without_the_server() {
    let (messenger, _events) = TestMessenger::new();
    messenger.add_user("bob", false);
    for text in ["", " @ ", "bob smith", "bob@home"] {
        let refused = find(messenger.as_ref(), &Handles::default(), text)
            .await
            .unwrap_err();
        assert_eq!(refused.code, ActionCode::NotFound, "{text}");
        assert_eq!(refused.detail, format!("not a handle: {text}"));
    }
    assert_eq!(lookups(&messenger), [""; 0]);
}

#[tokio::test]
async fn an_unknown_user_and_a_failed_lookup_are_told_apart() {
    let (messenger, _events) = TestMessenger::new();
    let unknown = find(messenger.as_ref(), &Handles::default(), "@nobody")
        .await
        .unwrap_err();
    assert_eq!(unknown.code, ActionCode::NotFound);
    assert_eq!(unknown.detail, "no user @nobody");

    messenger.add_user("bob", false);
    messenger.fail_next("lookup", SdkError::Offline);
    let failed = find(messenger.as_ref(), &Handles::default(), "@bob")
        .await
        .unwrap_err();
    assert_ne!(failed.code, ActionCode::NotFound);
}
