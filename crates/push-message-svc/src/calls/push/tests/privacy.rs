//! What leaves the server, as the push service really receives it.

use push_domain::UserId;
use serde_json::Value;
use uuid::Uuid;

use super::env::{ALL, Env, Party, cancel, name_of, ring};
use crate::web_push::encrypt::MAX_MESSAGE_BYTES;
use crate::web_push::testing::server::Received;
use crate::web_push::who::who;

/// The ways that an id could be written.
fn spellings(id: Uuid) -> [String; 3] {
    use base64::Engine as _;
    let base64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id.as_bytes());
    [id.to_string(), id.simple().to_string(), base64]
}

fn assert_names_nobody(text: &str, ids: &[Uuid]) {
    for id in ids {
        for spelling in spellings(*id) {
            assert!(!text.contains(&spelling), "{spelling} in {text}");
        }
    }
}

/// The request line and the headers, without the signed token of the server.
fn head(request: &Received) -> String {
    let headers = request
        .headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\n"));
    format!("{}\n{}", request.line, headers.collect::<String>())
}

fn keys(news: &Value) -> Vec<&str> {
    news.as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

#[tokio::test]
async fn a_push_names_no_person_no_device_and_no_call() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let laptop = Party {
        device: env.device_of(bob.user).await,
        ..bob
    };
    let phone = env.subscribe(bob, "phone", ALL).await;
    let notebook = env.subscribe(laptop, "laptop", ALL).await;
    let expected = |key| who(key, alice.user);
    let (phone_who, notebook_who) = (expected(&phone.who_key), expected(&notebook.who_key));

    let call = ring(&env.service, alice, bob).await;
    let rings = env.requests(2).await;
    let phone_again = env.subscribe(bob, "phone-again", ALL).await;
    let phone_again_who = expected(&phone_again.who_key);
    cancel(&env.service, alice, call).await;
    let requests = env.requests(4).await;

    let ids = [
        call,
        alice.user.0,
        alice.device.0,
        bob.user.0,
        bob.device.0,
        laptop.device.0,
    ];
    for request in &requests {
        assert_names_nobody(&head(request), &ids);
        assert_eq!(request.body.len(), 86 + MAX_MESSAGE_BYTES + 1 + 16);
        assert_eq!(request.headers.len(), 9, "{:?}", request.headers);
    }
    let (on_phone, on_notebook) = (phone.read(&rings), notebook.read(&rings));
    let end = phone_again.read(&requests);
    assert_eq!(on_phone["who"], phone_who);
    assert_eq!(on_notebook["who"], notebook_who);
    assert_eq!(end["who"], phone_again_who);
    assert_ne!(on_phone["who"], on_notebook["who"]);
    for news in [&on_phone, &on_notebook, &end] {
        assert_names_nobody(&news.to_string(), &ids);
        assert_eq!(news["id"], on_phone["id"]);
        let id = news["id"].as_str().unwrap();
        assert!(requests.iter().all(|request| !head(request).contains(id)));
        assert_eq!(news["v"], 1);
    }
    assert_eq!(keys(&on_phone), ["expires_at", "id", "kind", "v", "who"]);
    assert_eq!(
        keys(&end),
        ["expires_at", "id", "kind", "reason", "v", "who"]
    );
}

/// A push service that serves two devices of a person must not see that they belong together.
#[tokio::test]
async fn each_device_has_its_own_topic_and_an_end_has_that_of_its_ring() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let device = env.device_of(bob.user).await;
    env.subscribe(bob, "phone", ALL).await;
    env.subscribe(Party { device, ..bob }, "laptop", ALL).await;

    let call = ring(&env.service, alice, bob).await;
    env.requests(2).await;
    cancel(&env.service, alice, call).await;

    let requests = env.requests(4).await;
    let topics = |name| -> Vec<&str> {
        let mine = requests.iter().filter(|request| name_of(request) == name);
        mine.map(|request| request.header("topic")).collect()
    };
    let (phone, laptop) = (topics("phone"), topics("laptop"));
    assert_eq!(phone[0], phone[1]);
    assert_eq!(laptop[0], laptop[1]);
    assert_ne!(phone[0], laptop[0]);
}

#[tokio::test]
async fn each_call_has_its_own_topic() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;

    for count in [2, 4] {
        let call = ring(&env.service, alice, bob).await;
        env.requests(count - 1).await;
        cancel(&env.service, alice, call).await;
        env.requests(count).await;
    }

    let requests = env.requests(4).await;
    assert_ne!(requests[0].header("topic"), requests[2].header("topic"));
}

/// The metrics are open to whoever runs the server, so they name nobody either.
#[tokio::test]
async fn the_metrics_hold_no_id() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    env.subscribe(bob, "phone", ALL).await;
    let call = ring(&env.service, alice, bob).await;
    env.requests(1).await;

    let text = env.metrics.render(None);

    assert!(text.contains("service=\"google\",outcome=\"accepted\",status=\"2xx\"} 1\n"));
    let UserId(caller) = alice.user;
    assert_names_nobody(&text, &[call, caller, bob.user.0, bob.device.0]);
}
