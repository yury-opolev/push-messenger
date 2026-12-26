mod proxied;

use std::sync::Mutex;

use ring::agreement::{ECDH_P256, EphemeralPrivateKey};
use ring::rand::SystemRandom;

use super::super::endpoint::{PushService, Services};
use super::super::testing::server::{HOST, PushServer, Reply};
use super::super::testing::{FixedResolver, vapid};
use super::*;

const CREATED: Reply = Reply::Head("HTTP/1.1 201 Created");
const SECRET_PATH: &str = "/fcm/send/device-1:secret-token";
const PAYLOAD: &[u8] = b"payload-of-the-test";
const RANDOM_TOPIC: &str = "q83vEjRWeJCrze8SNFZ4kA";
/// Set in the child process of the proxy test.
const DEAD_PROXY: &str = "http://127.0.0.1:1";

/// The product's client, except that it trusts the test server and finds it at every name.
fn client(server: &PushServer) -> PushClient {
    let resolver = FixedResolver::new(&[&server.address.to_string()]);
    client_with(server, resolver)
}

impl PushClient {
    /// The client for the tests of other modules. Every name leads to `server`.
    pub(crate) fn for_tests(server: &PushServer) -> Self {
        client(server)
    }
}

fn client_with(server: &PushServer, resolver: impl Resolve + 'static) -> PushClient {
    let http = http_client(resolver)
        .add_root_certificate(server.certificate.clone())
        .build()
        .unwrap();
    PushClient {
        http,
        tokens: Tokens::new(vapid()),
    }
}

fn endpoint() -> Endpoint {
    let services = Services::new([PushService::Google]);
    Endpoint::parse(&format!("https://{HOST}{SECRET_PATH}"), &services).unwrap()
}

fn subscriber() -> SubscriberKeys {
    let private_key = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
    let public_key = private_key.compute_public_key().unwrap();
    SubscriberKeys::new(public_key.as_ref(), &[7; 16]).unwrap()
}

/// Sends one message that must be handed over within `time_left`.
async fn send_within(client: &PushClient, time_left: Duration) -> Outcome {
    send_useful_for(client, Duration::from_secs(60), time_left).await
}

/// Sends one message that is of use for `lifetime`.
async fn send_useful_for(client: &PushClient, lifetime: Duration, time_left: Duration) -> Outcome {
    let topic = Topic::new(RANDOM_TOPIC).unwrap();
    let now = Instant::now();
    let message = Message {
        payload: PAYLOAD,
        topic: &topic,
        urgency: Urgency::High,
        expires_at: now + lifetime,
        deadline: now + time_left,
    };
    client.send(&endpoint(), &subscriber(), &message).await
}

async fn send(client: &PushClient) -> Outcome {
    send_within(client, Duration::from_secs(20)).await
}

/// The outcome and the number of requests when the server gives `replies`.
async fn outcome_of(replies: &[Reply]) -> (Outcome, usize) {
    let server = PushServer::start(replies).await;
    let outcome = send(&client(&server)).await;
    (outcome, server.received().len())
}

#[tokio::test]
async fn hands_a_message_to_the_push_service() {
    let server = PushServer::start(&[CREATED]).await;

    assert_eq!(send(&client(&server)).await, Outcome::Accepted);

    let requests = server.received();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.line, format!("POST {SECRET_PATH} HTTP/1.1"));
    assert_eq!(request.header("host"), HOST);
    assert_eq!(request.header("content-encoding"), "aes128gcm");
    assert_eq!(request.header("urgency"), "high");
    assert_eq!(request.header("topic"), RANDOM_TOPIC);
    let time_to_live: u64 = request.header("ttl").parse().unwrap();
    assert!((50..=60).contains(&time_to_live), "{time_to_live}");
}

/// What a push service can see. A new header must be added here on purpose.
#[tokio::test]
async fn a_request_holds_only_the_headers_it_needs() {
    let server = PushServer::start(&[CREATED]).await;

    send(&client(&server)).await;

    let request = server.received().remove(0);
    let mut names: Vec<&str> = request.headers.iter().map(|(name, _)| &**name).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "accept",
            "authorization",
            "content-encoding",
            "content-length",
            "content-type",
            "host",
            "topic",
            "ttl",
            "urgency",
        ]
    );
    assert_eq!(request.header("accept"), "*/*");
    assert_eq!(request.header("content-type"), "application/octet-stream");
    let authorization = request.header("authorization");
    let (token, key) = authorization.split_once(", k=").unwrap();
    assert!(token.starts_with("vapid t="));
    assert_eq!(key.len(), 87, "a public key in base64url and nothing more");
}

#[tokio::test]
async fn the_payload_is_not_readable_in_the_body() {
    let server = PushServer::start(&[CREATED]).await;

    send(&client(&server)).await;

    let body = server.received().remove(0).body;
    assert!(body.len() > PAYLOAD.len());
    assert!(!body.windows(PAYLOAD.len()).any(|part| part == PAYLOAD));
}

#[tokio::test]
async fn a_missing_subscription_is_gone() {
    for reply in ["HTTP/1.1 404 Not Found", "HTTP/1.1 410 Gone"] {
        assert_eq!(outcome_of(&[Reply::Head(reply)]).await, (Outcome::Gone, 1));
    }
}

#[tokio::test]
async fn a_refused_message_is_not_sent_again() {
    let (outcome, requests) = outcome_of(&[Reply::Head("HTTP/1.1 403 Forbidden"), CREATED]).await;

    assert_eq!(outcome, Outcome::Rejected(StatusCode::FORBIDDEN));
    assert_eq!(requests, 1);
}

/// Anybody can invent a name. Only a host that took a message counts as real, so an invented one
/// cannot push the token of a real one out.
#[tokio::test]
async fn only_an_accepted_message_proves_a_host() {
    let audience = endpoint().audience();
    for head in ["HTTP/1.1 404 Not Found", "HTTP/1.1 403 Forbidden"] {
        let server = PushServer::start(&[Reply::Head(head)]).await;
        let client = client(&server);
        send(&client).await;
        assert!(!client.tokens.is_proven(&audience), "{head}");
    }
    let server = PushServer::start(&[CREATED]).await;
    let nowhere = client_with(&server, FixedResolver::failing());
    assert_eq!(send(&nowhere).await, Outcome::Unreachable);
    assert!(!nowhere.tokens.is_proven(&audience));

    let client = client(&server);
    assert_eq!(send(&client).await, Outcome::Accepted);
    assert!(client.tokens.is_proven(&audience));
}

#[tokio::test]
async fn follows_no_redirect() {
    let redirect = "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://fcm.googleapis.com/other";

    let (outcome, requests) = outcome_of(&[Reply::Head(redirect), CREATED]).await;

    assert_eq!(outcome, Outcome::Rejected(StatusCode::TEMPORARY_REDIRECT));
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn tries_a_busy_service_once_more_with_the_same_body() {
    let busy = Reply::Head("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0");
    let server = PushServer::start(&[busy, CREATED]).await;

    assert_eq!(send(&client(&server)).await, Outcome::Accepted);

    let requests = server.received();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].body == requests[1].body);
}

/// Whoever waits can also find out that the message is not wanted any more.
#[tokio::test]
async fn the_caller_decides_whether_a_second_try_makes_sense() {
    let busy = Reply::Head("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 3");
    let server = PushServer::start(&[busy, CREATED]).await;
    let topic = Topic::new(RANDOM_TOPIC).unwrap();
    let now = Instant::now();
    let message = Message {
        payload: PAYLOAD,
        topic: &topic,
        urgency: Urgency::High,
        expires_at: now + Duration::from_secs(60),
        deadline: now + Duration::from_secs(20),
    };
    let asked = Mutex::new(None);
    let refuse = |delay| {
        *asked.lock().unwrap() = Some(delay);
        std::future::ready(None::<()>)
    };

    let outcome = client(&server)
        .send_with(&endpoint(), &subscriber(), &message, refuse)
        .await;

    assert_eq!(outcome, Outcome::Busy(StatusCode::TOO_MANY_REQUESTS));
    assert_eq!(*asked.lock().unwrap(), Some(Duration::from_secs(3)));
    assert_eq!(server.received().len(), 1);
}

#[tokio::test]
async fn gives_up_after_the_second_try() {
    let busy = Reply::Head("HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0");

    let (outcome, requests) = outcome_of(&[busy, busy, CREATED]).await;

    assert_eq!(outcome, Outcome::Busy(StatusCode::SERVICE_UNAVAILABLE));
    assert_eq!(requests, 2);
}

#[tokio::test]
async fn waits_as_long_as_the_service_asks() {
    let busy = Reply::Head("HTTP/1.1 500 Internal Server Error\r\nRetry-After: 1");
    let started = Instant::now();

    let (outcome, _) = outcome_of(&[busy, CREATED]).await;

    assert_eq!(outcome, Outcome::Accepted);
    assert!(started.elapsed() >= Duration::from_secs(1));
}

#[tokio::test]
async fn does_not_wait_beyond_the_deadline() {
    for head in [
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 3600",
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 18446744073709551615",
    ] {
        let (outcome, requests) = outcome_of(&[Reply::Head(head), CREATED]).await;

        assert_eq!(outcome, Outcome::Busy(StatusCode::TOO_MANY_REQUESTS));
        assert_eq!(requests, 1);
    }
}

#[tokio::test]
async fn a_silent_service_is_left_at_the_deadline() {
    let server = PushServer::start(&[Reply::Silence]).await;
    let started = Instant::now();

    let outcome = send_within(&client(&server), Duration::from_millis(500)).await;

    assert_eq!(outcome, Outcome::Unreachable);
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn does_not_read_the_body_of_an_answer() {
    assert_eq!(outcome_of(&[Reply::Endless]).await, (Outcome::Accepted, 1));
}

#[tokio::test]
async fn does_not_connect_to_an_address_that_is_not_public() {
    let server = PushServer::start(&[CREATED]).await;
    let local = FixedResolver::new(&[&server.address.to_string()]);

    let outcome = send(&client_with(&server, PublicResolver(local))).await;

    assert_eq!(outcome, Outcome::Unreachable);
    assert_eq!(server.connections(), 0);
}

/// The client as the service makes it, with the name lookup of this machine.
#[tokio::test]
async fn the_real_client_does_not_connect_to_this_machine() {
    let client = PushClient::new(vapid(), None).unwrap();

    let error = client.http.get("https://localhost/").send().await;

    let error = format!("{:?}", error.unwrap_err());
    assert!(error.contains("NoPublicAddress"), "{error}");
}

#[tokio::test]
async fn does_not_talk_to_a_server_with_an_unknown_certificate() {
    let server = PushServer::start(&[CREATED]).await;
    let http = http_client(FixedResolver::new(&[&server.address.to_string()]));
    let client = PushClient {
        http: http.build().unwrap(),
        tokens: Tokens::new(vapid()),
    };

    assert_eq!(send(&client).await, Outcome::Unreachable);
    assert_eq!(server.connections(), 1);
    assert_eq!(server.received().len(), 0);
}

#[tokio::test]
async fn speaks_only_https() {
    let server = PushServer::start(&[CREATED]).await;

    let request = client(&server).http.get(format!("http://{HOST}/"));

    assert!(request.send().await.unwrap_err().is_builder());
    assert_eq!(server.connections(), 0);
}

/// The settings of a process cannot be changed safely in a test, so a child process runs `test` of
/// this module, with a proxy that does not answer and `exceptions` from it.
fn passes_beside_a_dead_proxy(test: &str, exceptions: Option<&str>) {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", &format!("web_push::send::tests::{test}")]);
    for name in ["HTTPS_PROXY", "ALL_PROXY", "HTTP_PROXY"] {
        command.env(name, DEAD_PROXY);
        command.env(name.to_lowercase(), DEAD_PROXY);
    }
    for name in ["NO_PROXY", "no_proxy"] {
        command.env_remove(name);
        command.envs(exceptions.map(|exceptions| (name, exceptions)));
    }
    let output = command.output().unwrap();

    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
fn uses_no_proxy_from_the_environment() {
    passes_beside_a_dead_proxy("hands_a_message_to_the_push_service", None);
}

#[tokio::test]
async fn sends_nothing_after_the_deadline() {
    let server = PushServer::start(&[CREATED]).await;

    let outcome = send_within(&client(&server), Duration::ZERO).await;

    assert_eq!(outcome, Outcome::TooLate);
    assert_eq!(server.connections(), 0);
}

/// A push service may refuse a TTL of 0, and nobody could still act on the message.
#[tokio::test]
async fn sends_nothing_in_the_last_second() {
    let server = PushServer::start(&[CREATED]).await;

    let outcome = send_useful_for(
        &client(&server),
        Duration::from_millis(900),
        Duration::from_secs(20),
    )
    .await;

    assert_eq!(outcome, Outcome::TooLate);
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn a_second_try_that_comes_too_late_leaves_the_first_answer() {
    let busy = Reply::Head("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1");
    let server = PushServer::start(&[busy, CREATED]).await;

    let outcome = send_useful_for(
        &client(&server),
        Duration::from_millis(1900),
        Duration::from_secs(20),
    )
    .await;

    assert_eq!(outcome, Outcome::Busy(StatusCode::TOO_MANY_REQUESTS));
    assert_eq!(server.received().len(), 1);
}

#[tokio::test]
async fn messages_to_one_service_carry_the_same_token() {
    let server = PushServer::start(&[CREATED, CREATED]).await;
    let client = client(&server);

    tokio::join!(send(&client), send(&client));

    let requests = server.received();
    assert_eq!(requests.len(), 2);
    let tokens = [0, 1].map(|index: usize| requests[index].header("authorization"));
    assert!(tokens[0] == tokens[1]);
}

/// A flood of invented hosts must not change the token of a service that took a message.
#[tokio::test]
async fn a_service_that_took_a_message_keeps_its_token() {
    let server = PushServer::start(&[CREATED, CREATED]).await;
    let client = client(&server);

    send(&client).await;
    for number in 0..1000 {
        let invented = format!("https://invented-{number}.push.apple.com");
        client.tokens.authorization(&invented, Utc::now()).unwrap();
    }
    send(&client).await;

    let requests = server.received();
    assert!(requests[0].header("authorization") == requests[1].header("authorization"));
}

#[tokio::test]
async fn sends_nothing_to_a_browser_with_a_bad_key() {
    let server = PushServer::start(&[CREATED]).await;
    let topic = Topic::new(RANDOM_TOPIC).unwrap();
    let later = Instant::now() + Duration::from_secs(20);
    let message = Message {
        payload: PAYLOAD,
        topic: &topic,
        urgency: Urgency::High,
        expires_at: later,
        deadline: later,
    };
    let not_on_the_curve = SubscriberKeys::new(&[4; 65], &[7; 16]).unwrap();

    let outcome = client(&server)
        .send(&endpoint(), &not_on_the_curve, &message)
        .await;

    assert_eq!(outcome, Outcome::NotSealed);
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_try_takes_no_more_than_five_seconds() {
    let now = Instant::now();
    let after = |seconds| now + Duration::from_secs(seconds);

    assert_eq!(try_timeout(after(60), now), Some(Duration::from_secs(5)));
    assert_eq!(try_timeout(after(2), now), Some(Duration::from_secs(2)));
    assert_eq!(try_timeout(now, now), None);
    assert_eq!(try_timeout(now, after(1)), None);
}

#[test]
fn reads_how_long_to_wait() {
    let now = DateTime::from_timestamp(784_111_777, 0).unwrap();
    let delay = |value: &str| {
        let value = HeaderValue::from_str(value).unwrap();
        retry_delay(&HeaderMap::from_iter([(RETRY_AFTER, value)]), now)
    };

    assert_eq!(delay("0"), Duration::ZERO);
    assert_eq!(delay("120"), Duration::from_secs(120));
    assert_eq!(
        delay("Sun, 06 Nov 1994 08:49:47 GMT"),
        Duration::from_secs(10)
    );
    assert_eq!(delay("Sun, 06 Nov 1994 08:49:07 GMT"), Duration::ZERO);
    for unclear in ["", "-1", "soon", "99999999999999999999999"] {
        assert_eq!(delay(unclear), DEFAULT_RETRY_DELAY, "{unclear}");
    }
    assert_eq!(retry_delay(&HeaderMap::new(), now), DEFAULT_RETRY_DELAY);
}

#[test]
fn a_topic_is_up_to_32_characters_of_base64url() {
    for topic in ["a", RANDOM_TOPIC, "-_09azAZ", &"a".repeat(32)] {
        assert!(Topic::new(topic).is_ok(), "{topic}");
    }
    for topic in [
        "",
        "a b",
        "a+b",
        "a/b",
        "a=",
        "a\r\nb",
        "\u{e4}",
        &"a".repeat(33),
    ] {
        assert_eq!(Topic::new(topic), Err(InvalidTopic), "{topic}");
    }
}

#[test]
fn names_each_outcome_for_the_log() {
    for (outcome, name, status_class) in [
        (Outcome::Accepted, "accepted", "2xx"),
        (Outcome::Gone, "gone", "4xx"),
        (Outcome::Busy(StatusCode::TOO_MANY_REQUESTS), "busy", "4xx"),
        (Outcome::Busy(StatusCode::BAD_GATEWAY), "busy", "5xx"),
        (Outcome::Rejected(StatusCode::FOUND), "rejected", "3xx"),
        (Outcome::Rejected(StatusCode::FORBIDDEN), "rejected", "4xx"),
        (Outcome::Unreachable, "unreachable", "none"),
        (Outcome::TooLate, "too_late", "none"),
        (Outcome::NotSealed, "not_sealed", "none"),
    ] {
        assert_eq!(outcome.name(), name);
        assert_eq!(outcome.status_class(), status_class, "{outcome:?}");
    }
}

/// Everything that is logged while the guard lives, at every level.
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_holds_no_address_key_or_payload() {
    use tracing_subscriber::util::SubscriberInitExt as _;

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&buffer);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || Captured(Arc::clone(&writer)))
        .finish();
    // With only one subscriber alive, tracing asks the thread that meets a log line first
    // whether anybody wants it. The thread of another test has none, and its "never" would be
    // kept for all threads. A second subscriber makes tracing ask every one of them.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    // Also takes what comes through the `log` crate, as the logging of the services does.
    let _guard = subscriber.set_default();
    tracing::callsite::rebuild_interest_cache();
    let server = PushServer::start(&[CREATED, Reply::Head("HTTP/1.1 410 Gone")]).await;
    let client = client(&server);

    send(&client).await;
    send(&client).await;
    send_within(&client, Duration::ZERO).await;

    let log = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    for expected in [
        r#"service="google" outcome="accepted" status="2xx""#,
        r#"service="google" outcome="gone" status="4xx""#,
        r#"service="google" outcome="too_late" status="none""#,
    ] {
        assert!(log.contains(expected), "{expected} is not in {log}");
    }
    assert!(
        log.contains("reqwest::connect"),
        "the lines of reqwest are not in {log}"
    );
    let request = server.received().remove(0);
    let (_, public_key) = request.header("authorization").split_once(", k=").unwrap();
    for secret in [
        "secret-token",
        "payload-of-the-test",
        "vapid",
        RANDOM_TOPIC,
        public_key,
    ] {
        assert!(!log.contains(secret), "{secret} is in {log}");
    }
}
