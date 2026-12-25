//! "device connected" and "connection ended" (docs/connection-logs.md), read from the log of
//! a gateway with real sockets.

use std::io;
use std::sync::OnceLock;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

use super::*;

const WAIT: Duration = Duration::from_secs(20);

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

/// The log of every test of this program.
fn log() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        let _ = tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || Captured(Arc::clone(&writer)))
            .try_init();
        buffer
    })
}

/// The lines so far that hold `text`.
fn lines_with(text: &str) -> Vec<Value> {
    let bytes = log().lock().unwrap().clone();
    String::from_utf8(bytes)
        .unwrap()
        .lines()
        .filter(|line| line.contains(text))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn fields_of(message: &str, text: &str) -> Vec<Value> {
    let lines = lines_with(text).into_iter();
    lines
        .map(|line| line["fields"].clone())
        .filter(|fields| fields["message"] == message)
        .collect()
}

/// The end lines that hold `text`, once there are `count`; and a moment later no more.
async fn endings(text: &str, count: usize) -> Vec<Value> {
    let there = async {
        while fields_of("connection ended", text).len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let in_time = tokio::time::timeout(WAIT, there).await;
    assert!(
        in_time.is_ok(),
        "no {count} end lines: {:?}",
        lines_with(text)
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let endings = fields_of("connection ended", text);
    assert_eq!(endings.len(), count, "{endings:?}");
    endings
}

/// Phase, who ended it, reason and close code.
fn told(line: &Value) -> (String, String, String, Option<u64>) {
    let word = |name: &str| line[name].as_str().unwrap().to_owned();
    (
        word("phase"),
        word("ended_by"),
        word("reason"),
        line["close_code"].as_u64(),
    )
}

fn end(
    phase: &str,
    by: &str,
    reason: &str,
    code: Option<u64>,
) -> (String, String, String, Option<u64>) {
    (phase.into(), by.into(), reason.into(), code)
}

fn in_visit(frame: Body, visit: Uuid) -> Body {
    let Body::Identify(identify) = frame else {
        panic!("not an Identify");
    };
    Body::Identify(Identify {
        session_id: Some(id_bytes(visit)),
        ..identify
    })
}

/// A connection in a visit of its own that has only sent `Identify`.
async fn identifying(stack: &Stack, frame: Body) -> (Socket, String) {
    log();
    let visit = Uuid::new_v4();
    let mut socket = connect(stack).await;
    send(&mut socket, in_visit(frame, visit)).await;
    (socket, visit.to_string())
}

/// A connection in a visit of its own that is ready.
async fn visiting(stack: &Stack, user: Uuid, device: Uuid) -> (Socket, String) {
    let (mut socket, visit) = identifying(stack, identify(stack, user, device)).await;
    assert!(matches!(next(&mut socket).await, Body::Ready(_)));
    (socket, visit)
}

#[tokio::test]
async fn both_lines_name_the_connection_the_visit_and_the_device() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let (mut socket, visit) = visiting(&stack, user, device).await;
    send(&mut socket, Body::Ping(Ping {})).await;
    next(&mut socket).await;
    socket.close(None).await.unwrap();

    let ended = endings(&visit, 1).await.remove(0);
    assert_eq!(told(&ended), end("ready", "client", "client_closed", None));
    assert_eq!(ended["frames_in"], 2);
    assert_eq!(ended["frames_out"], 2);
    let connected = fields_of("device connected", &visit).remove(0);
    for line in [&ended, &connected] {
        assert_eq!(line["connection"], ended["connection"]);
        assert_eq!(line["user"], user.to_string());
        assert_eq!(line["device"], device.to_string());
    }
    assert!(connected["ready_after_ms"].is_u64());
}

#[tokio::test]
async fn a_client_that_leaves_without_a_word_is_lost() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let (socket, visit) = visiting(&stack, user, device).await;
    drop(socket);
    let ended = endings(&visit, 1).await;
    assert_eq!(told(&ended[0]), end("ready", "lost", "lost", None));
}

#[tokio::test]
async fn a_socket_that_stays_silent_or_starts_wrongly_has_a_line_too() {
    log();
    let stack = stack().await;
    let mut silent = connect(&stack).await;
    let mut wrong = connect(&stack).await;
    send(&mut wrong, Body::Ping(Ping {})).await;
    assert_eq!(close_code(&mut wrong).await, 1002);
    let expected = end("opened", "server", "not_identify", Some(1002));
    let wrong = fields_of("connection ended", "\"not_identify\"");
    assert!(wrong.iter().any(|line| told(line) == expected), "{wrong:?}");

    assert_eq!(close_code(&mut silent).await, 1002);
    let timed_out = || fields_of("connection ended", "\"identify_timeout\"");
    let there = async {
        while timed_out().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(WAIT, there).await.unwrap();
    let ended = timed_out().remove(0);
    let expected = end("opened", "server", "identify_timeout", Some(1002));
    assert_eq!(told(&ended), expected);
    assert!(ended["lasted_ms"].as_u64().unwrap() >= 4_900, "{ended}");
}

/// WebSocket pings are no frames, and a text message is one that nobody can read.
#[tokio::test]
async fn pings_and_text_messages_are_told_apart() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut first = connect(&stack).await;
    let ping = || Message::Ping(Vec::new().into());
    first.send(ping()).await.unwrap();
    let visit = Uuid::new_v4();
    let frame = in_visit(identify(&stack, user, device), visit);
    send(&mut first, frame).await;
    assert!(matches!(next(&mut first).await, Body::Ready(_)));
    first.send(ping()).await.unwrap();
    first.send(Message::Text("hello".into())).await.unwrap();
    let Body::Error(error) = next(&mut first).await else {
        panic!("a text message was taken");
    };
    assert_eq!(error.code(), ErrorCode::BadFrame);
    first.close(None).await.unwrap();
    let ended = endings(&visit.to_string(), 1).await;
    assert_eq!(ended[0]["frames_in"], 2);

    let mut second = connect(&stack).await;
    second.send(Message::Text("hello".into())).await.unwrap();
    assert_eq!(close_code(&mut second).await, 1002);
}

#[tokio::test]
async fn a_shutdown_ends_a_socket_that_has_not_identified() {
    log();
    let stack = stack().await;
    let mut silent = connect(&stack).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    stack.shutdown.cancel();
    assert_eq!(close_code(&mut silent).await, 4005);
    let all = fields_of("connection ended", "\"shutting_down\"");
    let expected = end("opened", "server", "shutting_down", Some(4005));
    assert!(all.iter().any(|line| told(line) == expected), "{all:?}");
}

#[tokio::test]
async fn a_refused_identify_says_why() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let broken = Body::Identify(Identify {
        token: "not a token".to_owned(),
        ..Identify::default()
    });
    let old = identify_issued(&stack, user, device, now() - 60 * 60);
    let unknown = identify(&stack, user, Uuid::now_v7());
    for (frame, reason, code) in [
        (broken, "bad_token", 4001),
        (old, "token_expired", 4002),
        (unknown, "refused_by_messaging", 4006),
    ] {
        let (mut socket, visit) = identifying(&stack, frame).await;
        assert_eq!(u64::from(close_code(&mut socket).await), code);
        let ended = endings(&visit, 1).await;
        let expected = end("identifying", "server", reason, Some(code));
        assert_eq!(told(&ended[0]), expected);
    }
}

/// A gateway beside the one of `stack` that reaches neither auth-svc nor message-svc, or
/// only the first.
async fn cut_off(stack: &Stack, auth_url: Option<String>) -> SocketAddr {
    let port = stack._redis.get_host_port_ipv4(6379).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let health = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = "http://127.0.0.1:1".to_owned();
    let config = Config {
        message_svc_url: nowhere.clone(),
        redis: push_credentials::RedisTarget::Password {
            url: format!("redis://127.0.0.1:{port}"),
        },
        auth_url: auth_url.unwrap_or(nowhere),
        listen_addr: listener.local_addr().unwrap(),
        health_addr: health.local_addr().unwrap(),
        ..stack.config.clone()
    };
    let address = config.listen_addr;
    tokio::spawn(serve(config, listener, health, stack.shutdown.clone()));
    address
}

#[tokio::test]
async fn a_gateway_that_reaches_nobody_says_what_is_missing() {
    log();
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let with_keys = Some(stack.config.auth_url.clone());
    for (auth_url, reason) in [
        (None, "token_keys_unavailable"),
        (with_keys, "messaging_unavailable"),
    ] {
        let has_keys = auth_url.is_some();
        let gateway = cut_off(&stack, auth_url).await;
        if has_keys {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let url = format!("ws://{gateway}/v1/socket");
        let (mut socket, _) = connect_async(url).await.unwrap();
        let visit = Uuid::new_v4();
        let frame = in_visit(identify(&stack, user, device), visit);
        send(&mut socket, frame).await;
        assert_eq!(close_code(&mut socket).await, 1011);
        let ended = endings(&visit.to_string(), 1).await;
        let expected = end("identifying", "server", reason, Some(1011));
        assert_eq!(told(&ended[0]), expected);
    }
}

#[tokio::test]
async fn a_device_that_connects_too_often_says_so() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    for _ in 0..30 {
        drop(ready(&stack, user, device).await);
    }
    let (mut socket, visit) = identifying(&stack, identify(&stack, user, device)).await;
    assert_eq!(close_code(&mut socket).await, 4004);
    let ended = endings(&visit, 1).await;
    let expected = end("identifying", "server", "too_many_connections", Some(4004));
    assert_eq!(told(&ended[0]), expected);
}

#[tokio::test]
async fn a_flood_of_acks_can_be_recognised_from_the_end_line_alone() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let (mut socket, visit) = visiting(&stack, user, device).await;
    let ack = Body::Ack(Ack {
        conversation_id: id_bytes(Uuid::now_v7()),
        seq: 1,
    });
    // More than the burst: the budget refills a little while they are handled.
    for _ in 0..300 {
        let message = Message::Binary(encode_frame(ack.clone()).into());
        if socket.send(message).await.is_err() {
            break;
        }
    }
    let ended = endings(&visit, 1).await;
    let expected = end("ready", "server", "too_many_frames", Some(4004));
    assert_eq!(told(&ended[0]), expected);
    let frames = ended[0]["frames"].as_str().unwrap();
    let acks = frames.strip_prefix("ack=").unwrap();
    let acks: u32 = acks.strip_suffix(" identify=1").unwrap().parse().unwrap();
    assert!((101..=300).contains(&acks), "{frames}");
}

#[tokio::test]
async fn a_frame_that_is_too_big_or_broken_says_so() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let (mut big, big_visit) = visiting(&stack, user, device).await;
    let too_big = vec![0u8; MAX_FRAME_BYTES + 1];
    big.send(Message::Binary(too_big.into())).await.unwrap();
    assert_eq!(close_code(&mut big).await, 1009);
    let ended = endings(&big_visit, 1).await;
    let expected = end("ready", "server", "frame_too_big", Some(1009));
    assert_eq!(told(&ended[0]), expected);

    let (mut broken, broken_visit) = visiting(&stack, user, device).await;
    let MaybeTlsStream::Plain(stream) = broken.get_mut() else {
        panic!("no TLS in this test");
    };
    // An operation code that RFC 6455 reserves, masked and empty.
    stream.write_all(&[0x83, 0x80, 0, 0, 0, 0]).await.unwrap();
    let ended = endings(&broken_visit, 1).await;
    assert_eq!(
        told(&ended[0]),
        end("ready", "server", "protocol_error", None)
    );
}

#[tokio::test]
async fn a_silent_client_and_a_shutdown_say_so() {
    let stack = stack_with(0, Duration::from_secs(1)).await;
    let (user, device) = person(&stack).await;
    let (_idle, idle_visit) = visiting(&stack, user, device).await;
    let ended = endings(&idle_visit, 1).await;
    let expected = end("ready", "server", "idle", Some(1008));
    assert_eq!(told(&ended[0]), expected);

    let (_open, open_visit) = visiting(&stack, user, device).await;
    stack.shutdown.cancel();
    let ended = endings(&open_visit, 1).await;
    let expected = end("ready", "server", "shutting_down", Some(4005));
    assert_eq!(told(&ended[0]), expected);
}

#[tokio::test]
async fn a_token_that_is_not_renewed_or_not_the_device_s_says_so() {
    let stack = stack().await;
    let ttl = push_auth_core::tokens::ACCESS_TOKEN_TTL.as_secs() as i64;
    let (user, device) = person(&stack).await;
    let nearly_over = identify_issued(&stack, user, device, now() - ttl - 27);
    let (_lapsed, visit) = identifying(&stack, nearly_over).await;
    let ended = endings(&visit, 1).await;
    let expected = end("ready", "server", "token_expired", Some(4002));
    assert_eq!(told(&ended[0]), expected);

    let (mut socket, visit) = visiting(&stack, user, device).await;
    let (token, _) = stack.issuer.issue(user, Uuid::now_v7(), now());
    send(&mut socket, Body::ReAuth(ReAuth { token })).await;
    let ended = endings(&visit, 1).await;
    let expected = end("ready", "server", "bad_token", Some(4001));
    assert_eq!(told(&ended[0]), expected);
}

#[tokio::test]
async fn a_revocation_and_a_password_reset_say_so() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let (_alice, alice_visit) = visiting(&stack, alice, alice_device).await;
    let (_bob, bob_visit) = visiting(&stack, bob, bob_device).await;
    let revoked = stack
        .messaging
        .device_revoked(DeviceId(alice_device), UserId(alice));
    revoked.await.unwrap();
    let reset = stack.messaging.password_reset(UserId(bob), None);
    reset.await.unwrap();
    let ended = endings(&alice_visit, 1).await;
    let expected = end("ready", "server", "device_revoked", Some(4003));
    assert_eq!(told(&ended[0]), expected);
    let ended = endings(&bob_visit, 1).await;
    let expected = end("ready", "server", "password_reset", Some(4001));
    assert_eq!(told(&ended[0]), expected);
}

/// The visit id joins connections and decides nothing: the newer one of a device wins as
/// always, also when the older socket opened later.
#[tokio::test]
async fn one_visit_id_gives_all_connections_of_the_visit_in_order() {
    log();
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let visit = Uuid::new_v4();
    let mut opened_first = connect(&stack).await;
    let mut opened_second = connect(&stack).await;
    for socket in [&mut opened_second, &mut opened_first] {
        let frame = in_visit(identify(&stack, user, device), visit);
        send(socket, frame).await;
        assert!(matches!(next(socket).await, Body::Ready(_)));
    }
    assert_eq!(close_code(&mut opened_second).await, 4007);
    send(&mut opened_first, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut opened_first).await, Body::Pong(Pong {}));
    opened_first.close(None).await.unwrap();

    let ended = endings(&visit.to_string(), 2).await;
    let expected = end("ready", "server", "taken_over", Some(4007));
    assert_eq!(told(&ended[0]), expected);
    assert_eq!(
        told(&ended[1]),
        end("ready", "client", "client_closed", None)
    );
    assert_ne!(ended[0]["connection"], ended[1]["connection"]);
    // The other lines of the visit are found by the same search.
    let kicked = fields_of("connection kicked", &visit.to_string());
    assert_eq!(kicked.len(), 1);
}

#[tokio::test]
async fn a_search_for_a_visit_finds_no_text_of_the_client_and_no_address() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, _) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let frame = identify(&stack, alice, alice_device);
    let Body::Identify(Identify { token, .. }) = frame.clone() else {
        panic!("not an Identify");
    };
    let (mut socket, visit) = identifying(&stack, frame).await;
    assert!(matches!(next(&mut socket).await, Body::Ready(_)));
    let message = Send {
        client_msg_id: id_bytes(Uuid::now_v7()),
        conversation_id: conversation,
        content_type: ContentType::Text.into(),
        body: b"a very private message".to_vec(),
        ..Default::default()
    };
    send(&mut socket, Body::Send(message)).await;
    wait_for(&mut socket, |body| matches!(body, Body::SendAck(_))).await;
    let goodbye = CloseFrame {
        code: 1000.into(),
        reason: "a very private goodbye".into(),
    };
    socket.close(Some(goodbye)).await.unwrap();

    let ended = endings(&visit, 1).await;
    let expected = end("ready", "client", "client_closed", Some(1000));
    assert_eq!(told(&ended[0]), expected);
    // The security event of a refused token holds the address, so it must not be found.
    let broken = Body::Identify(Identify {
        token: "a very private token".to_owned(),
        ..Identify::default()
    });
    let (mut refused, refused_visit) = identifying(&stack, broken).await;
    assert_eq!(close_code(&mut refused).await, 4001);
    endings(&refused_visit, 1).await;
    let found = [lines_with(&visit), lines_with(&refused_visit)];
    for line in found.into_iter().flatten() {
        let line = line.to_string();
        for secret in ["very private", token.as_str(), "127.0.0.1"] {
            assert!(!line.contains(secret), "{line}");
        }
    }
}
