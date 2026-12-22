use std::sync::Mutex;

use push_bridge_control::{
    ErrorBody, Event, EventLine, McpOutcome, Request, Response, ServerLine, encode, parse_request,
    transport,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::*;
use crate::supervisor::Connection;

/// A bridge that answers every request as told and keeps what it was asked.
struct FakeBridge {
    seen: Arc<Mutex<Vec<Request>>>,
}

async fn serve(
    stream: tokio::io::DuplexStream,
    instance: String,
    answer: Option<ErrorBody>,
    seen: Arc<Mutex<Vec<Request>>>,
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let hello = Event::Hello {
        protocol: 1,
        bridge: "0.1.0".into(),
        pid: 1,
        instance,
    };
    let line = encode(&EventLine {
        event: hello,
        at: 1,
    });
    writer.write_all(line.as_bytes()).await.unwrap();
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let request = parse_request(&line).unwrap();
        let response = Response {
            id: request.id,
            ok: answer.is_none(),
            result: answer.is_none().then(|| json!({})),
            error: answer.clone(),
        };
        seen.lock().unwrap().push(request);
        let line = encode(&ServerLine::Response(response));
        writer.write_all(line.as_bytes()).await.unwrap();
    }
}

/// Dials fake bridges: the ones named in `running`; any other instance is not running.
struct FakeDial {
    running: Vec<String>,
    answer: Option<ErrorBody>,
    bridge: FakeBridge,
    dials: Arc<Mutex<u32>>,
}

#[async_trait::async_trait]
impl Dial for FakeDial {
    async fn dial(&self, instance: &str) -> io::Result<Connection> {
        *self.dials.lock().unwrap() += 1;
        if !self.running.iter().any(|running| running == instance) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "not running"));
        }
        let (stream, bridge) = tokio::io::duplex(64 * 1024);
        tokio::spawn(serve(
            bridge,
            instance.to_owned(),
            self.answer.clone(),
            self.bridge.seen.clone(),
        ));
        client::connect_stream(stream).await
    }
}

struct Fixture {
    router: Arc<McpRouter>,
    seen: Arc<Mutex<Vec<Request>>>,
    dials: Arc<Mutex<u32>>,
}

fn fixture(running: &[&str], answer: Option<ErrorBody>) -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let dials = Arc::new(Mutex::new(0));
    let dial = FakeDial {
        running: running.iter().map(|id| (*id).to_owned()).collect(),
        answer,
        bridge: FakeBridge { seen: seen.clone() },
        dials: dials.clone(),
    };
    Fixture {
        router: McpRouter::start(Arc::new(dial)),
        seen,
        dials,
    }
}

fn seen_for(instance: Option<&str>) -> McpSeen {
    McpSeen {
        instance: instance.map(str::to_owned),
        connection: "notes".into(),
        destination: "api.example.com:8443".into(),
        method: "tools/call".into(),
        tool: Some("search".into()),
        arguments: Some(json!({ "query": "weekly" })),
        status: McpOutcome::Ok,
        error_code: None,
        result_size: Some(12),
        started_ms: 1_700_000_000_000,
        duration_ms: 30,
    }
}

async fn wait_until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
async fn a_request_goes_to_the_bridge_it_is_for_as_a_record() {
    let f = fixture(&["0011223344556677"], None);

    f.router.seen(seen_for(Some("0011223344556677")));
    wait_until(|| !f.seen.lock().unwrap().is_empty()).await;

    let requests = f.seen.lock().unwrap().clone();
    let Call::RecordMcp(record) = &requests[0].call else {
        panic!("a record_mcp call");
    };
    assert_eq!(record.destination, "api.example.com:8443");
    assert_eq!(record.arguments, Some(json!({ "query": "weekly" })));
    assert_eq!(
        (record.status, record.result_size, record.duration_ms),
        (McpOutcome::Ok, Some(12), 30)
    );
    assert_eq!(f.router.dropped(), 0);
}

#[tokio::test]
async fn one_channel_serves_all_the_requests_of_a_bridge() {
    let f = fixture(&["0011223344556677"], None);

    for _ in 0..3 {
        f.router.seen(seen_for(Some("0011223344556677")));
    }
    wait_until(|| f.seen.lock().unwrap().len() == 3).await;

    assert_eq!(*f.dials.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_request_for_an_unknown_bridge_or_none_is_dropped_and_counted() {
    let f = fixture(&["0011223344556677"], None);

    f.router.seen(seen_for(Some("ffffffffffffffff")));
    f.router.seen(seen_for(None));
    wait_until(|| f.router.dropped() == 2).await;

    assert!(f.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_bridge_that_refuses_a_record_costs_a_drop_not_the_channel() {
    let refusal = ErrorBody {
        code: "too_fast".into(),
        message: "slow down".into(),
    };
    let f = fixture(&["0011223344556677"], Some(refusal));

    f.router.seen(seen_for(Some("0011223344556677")));
    f.router.seen(seen_for(Some("0011223344556677")));
    wait_until(|| f.router.dropped() == 2).await;

    assert_eq!(*f.dials.lock().unwrap(), 1);
}

/// A dial that never finishes: the router's task is stuck, and its queue fills.
struct Stuck;

#[async_trait::async_trait]
impl Dial for Stuck {
    async fn dial(&self, _instance: &str) -> io::Result<Connection> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_full_queue_drops_without_waiting() {
    let router = McpRouter::start(Arc::new(Stuck));

    for _ in 0..(QUEUE + 40) {
        router.seen(seen_for(Some("0011223344556677")));
    }

    assert!(router.dropped() >= 39, "dropped {}", router.dropped());
}

/// A bridge on a real endpoint that says it is `instance`, once for each of `who`.
async fn say_hello(mut listener: transport::Listener, who: Vec<String>) {
    for instance in who {
        let mut stream = listener.accept().await.unwrap();
        let hello = Event::Hello {
            protocol: 1,
            bridge: "0.1.0".into(),
            pid: 1,
            instance,
        };
        let line = encode(&EventLine {
            event: hello,
            at: 1,
        });
        stream.write_all(line.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn the_real_dial_reaches_a_bridge_of_that_instance_and_no_other() {
    let instance = format!("{:016x}", u64::from(std::process::id()) << 20 | 0x5a5a5);
    let Some(endpoint) = push_bridge_control::endpoint(&instance) else {
        return;
    };
    let listener = transport::Listener::bind(&endpoint).unwrap();
    let server = tokio::spawn(say_hello(
        listener,
        vec![instance.clone(), "ffffffffffffffff".into()],
    ));

    let right = EndpointDial.dial(&instance).await;
    let wrong = EndpointDial.dial(&instance).await;
    let nobody = EndpointDial.dial("00000000000000aa").await;

    assert!(right.is_ok());
    assert_eq!(wrong.err().unwrap().kind(), io::ErrorKind::InvalidData);
    assert!(nobody.is_err());
    server.await.unwrap();
}

#[test]
fn a_call_with_arguments_of_twenty_kib_is_kept_without_them_and_fits_a_line() {
    let mut seen = seen_for(Some("0011223344556677"));
    seen.arguments = Some(json!({ "text": "a".repeat(20 * 1024) }));

    let record = record_of(seen);

    assert_eq!(record.arguments, None);
    assert_eq!(record.check(), Ok(()));
    let line = encode(&Request {
        id: 1,
        call: Call::RecordMcp(record),
    });
    assert!(line.len() < push_bridge_control::MAX_LINE);
}
