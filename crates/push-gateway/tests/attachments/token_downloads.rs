//! Downloads with `Authorization: Bearer` in place of a signed link: the same bytes, headers
//! and refusals, for a member and for the owner of an agent.

use std::io;
use std::sync::{Mutex, OnceLock};

use reqwest::Method;
use reqwest::header::HeaderMap;

use super::downloads::{acked, link_to};
use super::*;

pub(super) const BOTH: [Capability; 2] = [Capability::Attachments, Capability::FileAttachments];

/// What alice sent to bob, and bob's links to it.
struct Sent {
    stack: Stack,
    alice: (Uuid, Uuid),
    bob: (Uuid, Uuid),
    image: Uuid,
    image_link: String,
    file: Uuid,
    file_link: String,
}

impl Sent {
    async fn new() -> Self {
        let stack = stack(true, 60).await;
        let (alice, bob) = (person(&stack).await, person(&stack).await);
        let conversation = direct_chat(&stack, alice.0, bob.0).await;
        let mut from = ready(&stack, alice.0, alice.1, &BOTH).await;
        let mut to = ready(&stack, bob.0, bob.1, &BOTH).await;
        let image = uploaded(&stack, alice.0, alice.1, png(24)).await;
        let bytes = pdf(40);
        let digest = Some(digest_header(&bytes));
        let answer = upload_file(&stack, alice, digest, &bytes).await;
        let answer: serde_json::Value = answer.json().await.unwrap();
        let file = answer["attachment_id"].as_str().unwrap().parse().unwrap();
        let sent = message(&conversation, "look", &[image, file]);
        send(&mut from, sent).await;
        let message_id = acked(&mut from).await;
        Self {
            image_link: link_to(&mut to, message_id.clone(), image).await,
            file_link: link_to(&mut to, message_id, file).await,
            stack,
            alice,
            bob,
            image,
            file,
        }
    }

    fn url(&self, attachment: Uuid) -> String {
        self.stack.url(&format!("/v1/attachments/{attachment}"))
    }

    async fn by_token(&self, attachment: Uuid, (user, device): (Uuid, Uuid)) -> reqwest::Response {
        let token = self.stack.token(user, device);
        get(&self.url(attachment), Some(&token)).await
    }
}

async fn get(url: &str, token: Option<&str>) -> reqwest::Response {
    fetch(Method::GET, url, token, None).await
}

async fn fetch(
    method: Method,
    url: &str,
    token: Option<&str>,
    range: Option<&str>,
) -> reqwest::Response {
    let mut request = reqwest::Client::new().request(method, url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(range) = range {
        request = request.header("range", range);
    }
    request.send().await.unwrap()
}

/// The headers that both forms must share: all but the date and what says who may cache.
fn shared(headers: &HeaderMap) -> HeaderMap {
    let mut headers = headers.clone();
    for name in ["date", "cache-control", "vary"] {
        headers.remove(name);
    }
    headers
}

pub(super) async fn refused(response: reqwest::Response) -> (u16, String) {
    (response.status().as_u16(), error_of(response).await)
}

#[tokio::test]
async fn a_token_gets_the_same_bytes_and_headers_as_a_link() {
    let sent = Sent::new().await;
    let token = sent.stack.token(sent.bob.0, sent.bob.1);
    for (attachment, link) in [(sent.image, &sent.image_link), (sent.file, &sent.file_link)] {
        for method in [Method::GET, Method::HEAD] {
            for range in [None, Some("bytes=5-20"), Some("bytes=-7")] {
                let case = format!("{method} {range:?} {link}");
                let url = sent.stack.url(link);
                let by_link = fetch(method.clone(), &url, None, range).await;
                let url = sent.url(attachment);
                let by_token = fetch(method.clone(), &url, Some(&token), range).await;

                assert!(by_link.status().is_success(), "{case}");
                assert_eq!(by_token.status(), by_link.status(), "{case}");
                let headers = by_token.headers();
                assert_eq!(shared(headers), shared(by_link.headers()), "{case}");
                assert_eq!(headers["cache-control"], "private, no-store", "{case}");
                assert_eq!(headers["vary"], "Authorization", "{case}");
                assert!(!by_link.headers().contains_key("vary"), "{case}");
                let bytes = by_token.bytes().await.unwrap();
                assert_eq!(bytes, by_link.bytes().await.unwrap(), "{case}");
                assert_eq!(bytes.is_empty(), method == Method::HEAD, "{case}");
            }
        }
    }
    let url = sent.url(sent.file);
    let past = fetch(Method::GET, &url, Some(&token), Some("bytes=99999-"));
    assert_eq!(past.await.status(), 416);
    sent.stack.stop().await;
}

#[tokio::test]
async fn a_download_without_a_right_to_it_is_refused_and_says_no_more_than_a_link() {
    let sent = Sent::new().await;
    let nobody = get(&sent.url(sent.file), None).await;
    assert_eq!(refused(nobody).await, (401, "unauthenticated".to_owned()));
    let garbled = get(&sent.url(sent.file), Some("not-a-token")).await;
    assert_eq!(refused(garbled).await, (401, "invalid_token".to_owned()));
    let old = sent
        .stack
        .issuer
        .issue(sent.bob.0, sent.bob.1, now() - 86_400);
    let expired = get(&sent.url(sent.file), Some(&old.0)).await;
    assert_eq!(refused(expired).await, (401, "token_expired".to_owned()));

    // A stranger learns the same about a file that exists and one that does not.
    let carol = person(&sent.stack).await;
    let hidden = sent.by_token(sent.file, carol).await;
    let hidden = (hidden.status(), hidden.text().await.unwrap());
    let missing = sent.by_token(Uuid::new_v4(), carol).await;
    assert_eq!(hidden.0, 404);
    assert_eq!(hidden, (missing.status(), missing.text().await.unwrap()));

    // The device is checked as for an upload.
    let elsewhere = sent.by_token(sent.file, (sent.bob.0, carol.1)).await;
    assert_eq!(refused(elsewhere).await, (403, "unknown_device".to_owned()));
    let unborn = sent.by_token(sent.file, (sent.bob.0, Uuid::now_v7())).await;
    assert_eq!(unborn.headers()["retry-after"], "1");
    assert_eq!(refused(unborn).await, (503, "device_not_ready".to_owned()));
    sent.stack.stop().await;
}

#[tokio::test]
async fn a_token_beside_any_part_of_a_link_is_ambiguous() {
    let sent = Sent::new().await;
    let token = sent.stack.token(sent.bob.0, sent.bob.1);
    let bare = sent.url(sent.file);
    for url in [
        sent.stack.url(&sent.file_link),
        format!("{bare}?sig="),
        format!("{bare}?exp=1"),
        format!("{bare}?u=x"),
    ] {
        let both = get(&url, Some(&token)).await;
        assert_eq!(
            refused(both).await,
            (400, "bad_request".to_owned()),
            "{url}"
        );
    }
    // Other parameters mean nothing, and a proxy's own login does not make a link ambiguous.
    let other = get(&format!("{bare}?v=1"), Some(&token)).await;
    assert_eq!(other.status(), 200);
    let basic = reqwest::Client::new()
        .get(sent.stack.url(&sent.file_link))
        .basic_auth("proxy", Some("login"));
    assert_eq!(basic.send().await.unwrap().status(), 200);
    sent.stack.stop().await;
}

#[tokio::test]
async fn an_owner_downloads_what_their_agent_may_see_until_the_agent_is_gone() {
    let stack = stack(true, 60).await;
    let (owner, sender) = (person(&stack).await, person(&stack).await);
    let agent = UserId::new();
    let svc = &stack.messaging;
    svc.enroll_agent(UserId(owner.0), agent).await.unwrap();
    let any = push_domain::AgentPolicy::AutoAny;
    svc.set_agent_policy(UserId(owner.0), agent, any)
        .await
        .unwrap();
    svc.contact_request(UserId(sender.0), agent).await.unwrap();
    let chat = svc.open_direct(UserId(sender.0), agent).await.unwrap();
    let image = uploaded(&stack, sender.0, sender.1, png(16)).await;
    let mut socket = ready(&stack, sender.0, sender.1, &BOTH).await;
    send(&mut socket, message(&id_bytes(chat.0), "for it", &[image])).await;
    acked(&mut socket).await;
    let url = stack.url(&format!("/v1/attachments/{image}"));
    let token = stack.token(owner.0, owner.1);

    let seen = get(&url, Some(&token)).await;
    assert_eq!(seen.status(), 200);
    assert_eq!(seen.headers()["cache-control"], "private, no-store");
    let own = get(&url, Some(&stack.token(sender.0, sender.1))).await;
    assert_eq!(seen.bytes().await.unwrap(), own.bytes().await.unwrap());
    let stranger = person(&stack).await;
    let stranger = get(&url, Some(&stack.token(stranger.0, stranger.1))).await;
    assert_eq!(refused(stranger).await, (404, "not_found".to_owned()));

    svc.user_deleted(agent).await.unwrap();
    let gone = get(&url, Some(&token)).await;
    assert_eq!(refused(gone).await, (404, "not_found".to_owned()));
    drop(socket);
    stack.stop().await;
}

struct Captured(Arc<Mutex<Vec<u8>>>);

impl io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The log of every test of this program: the gateway and message-svc both run in it.
pub(super) fn log() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || Captured(Arc::clone(&writer)))
            .init();
        buffer
    })
}

#[tokio::test]
async fn the_logs_of_the_gateway_and_message_svc_never_hold_the_token() {
    let log = log();
    let sent = Sent::new().await;
    let token = sent.stack.token(sent.bob.0, sent.bob.1);
    let carol = person(&sent.stack).await;
    let stranger = sent.stack.token(carol.0, carol.1);

    let url = sent.url(sent.file);
    assert_eq!(get(&url, Some(&token)).await.status(), 200);
    assert_eq!(get(&url, Some(&stranger)).await.status(), 404);
    let both = sent.stack.url(&sent.file_link);
    assert_eq!(get(&both, Some(&token)).await.status(), 400);
    let garbled = format!("{token}x");
    assert_eq!(get(&url, Some(&garbled)).await.status(), 401);
    let (alice, device) = sent.alice;
    let revoked = sent.stack.token(alice, device);
    let svc = &sent.stack.messaging;
    svc.device_revoked(DeviceId(device), UserId(alice))
        .await
        .unwrap();
    assert_eq!(get(&url, Some(&revoked)).await.status(), 403);
    sent.stack.stop().await;

    let log = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(log.contains("gateway"), "the log is captured");
    for token in [token, stranger, revoked] {
        assert!(!log.contains(&token));
        let signature = token.rsplit('.').next().unwrap();
        assert!(!log.contains(signature), "nor a part of it");
    }
}
