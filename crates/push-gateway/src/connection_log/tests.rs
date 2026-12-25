use std::io;

use push_proto::v1::{Ack, CallHangup, Identify, Ping, Pong};
use serde_json::Value;

use super::*;

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The fields of the lines that `work` writes.
fn lines_of(work: impl FnOnce()) -> Vec<Value> {
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, work);
    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    text.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].clone())
        .collect()
}

fn identify(session_id: Option<Vec<u8>>) -> Body {
    Body::Identify(Identify {
        token: "a-secret-token".to_owned(),
        session_id,
        ..Identify::default()
    })
}

fn open() -> ConnectionLog {
    ConnectionLog::open(StrangerLines::default())
}

#[test]
fn a_socket_that_the_gateway_drops_is_aborted_and_not_lost() {
    let lines = lines_of(|| {
        let log = open();
        let fault = std::panic::AssertUnwindSafe(move || {
            let _log = log;
            std::panic::resume_unwind(Box::new("a fault"));
        });
        assert!(std::panic::catch_unwind(fault).is_err());
    });
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert_eq!(line["message"], "connection ended");
    assert_eq!(line["phase"], "opened");
    assert_eq!(
        (&line["ended_by"], &line["reason"]),
        (&"server".into(), &"aborted".into())
    );
    for absent in [
        "session",
        "session_id_usable",
        "user",
        "close_code",
        "frames",
    ] {
        assert!(line.get(absent).is_none(), "{absent}: {line}");
    }
}

#[test]
fn the_first_of_two_endings_stays() {
    let lines = lines_of(|| {
        let mut log = open();
        log.end(EndedBy::Server, EndReason::SHUTTING_DOWN, Some(4005));
        log.end(EndedBy::Server, EndReason::TAKEN_OVER, Some(4007));
    });
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["reason"], "shutting_down");
    assert_eq!(lines[0]["close_code"], 4005);
}

#[test]
fn only_16_bytes_are_a_visit_id() {
    let id = Uuid::new_v4();
    let known = id.as_bytes().to_vec();
    for (sent, session, usable) in [
        (Some(known), Some(id.to_string()), None),
        (None, None, None),
        (Some(Vec::new()), None, Some(false)),
        (Some(vec![b'x'; 15]), None, Some(false)),
        (Some(vec![b'x'; 17]), None, Some(false)),
    ] {
        let lines = lines_of(|| {
            let mut log = open();
            log.received(Some(&identify(sent.clone())));
            log.identified(Uuid::nil(), Uuid::nil());
            log.connected();
        });
        assert_eq!(lines.len(), 2);
        for line in &lines {
            assert_eq!(
                line.get("session").cloned(),
                session.clone().map(Value::from)
            );
            let logged = line.get("session_id_usable").and_then(Value::as_bool);
            assert_eq!(logged, usable);
            assert!(!line.to_string().contains("xxx"), "{line}");
            assert!(!line.to_string().contains("a-secret-token"), "{line}");
        }
    }
}

#[test]
fn a_later_identify_does_not_change_the_visit() {
    let first = Uuid::new_v4();
    let lines = lines_of(|| {
        let mut log = open();
        for id in [first, Uuid::new_v4()] {
            log.received(Some(&identify(Some(id.as_bytes().to_vec()))));
        }
    });
    assert_eq!(lines[0]["session"], first.to_string());
}

#[test]
fn a_flood_is_counted_by_kind() {
    let flood = |reason: EndReason| {
        lines_of(|| {
            let mut log = open();
            for _ in 0..3 {
                log.received(Some(&Body::Ack(Ack::default())));
            }
            log.received(Some(&Body::Ping(Ping {})));
            log.received(Some(&Body::CallHangup(CallHangup::default())));
            log.received(Some(&Body::Pong(Pong {})));
            log.received(None);
            log.end(EndedBy::Server, reason, Some(4004));
        })
    };
    let line = flood(EndReason::TOO_MANY_FRAMES).remove(0);
    assert_eq!(line["frames"], "ack=3 unreadable=2 call_hangup=1 ping=1");
    assert_eq!(line["frames_in"], 7);
    assert!(flood(EndReason::IDLE)[0].get("frames").is_none());
}

#[tokio::test(start_paused = true)]
async fn strangers_get_ten_lines_a_second_and_the_next_line_counts_the_rest() {
    let strangers = StrangerLines::default();
    let stranger = || drop(ConnectionLog::open(strangers.clone()));
    let known = || {
        let mut log = ConnectionLog::open(strangers.clone());
        log.identified(Uuid::nil(), Uuid::nil());
    };
    let lines = lines_of(|| (0..15).for_each(|_| stranger()));
    assert_eq!(lines.len(), 10);
    let refused = || {
        let mut log = ConnectionLog::open(strangers.clone());
        log.received(Some(&identify(None)));
    };
    let lines = lines_of(|| (0..12).for_each(|_| refused()));
    assert_eq!(lines.len(), 10, "silent sockets do not use these up");
    assert_eq!(lines_of(known).len(), 1, "a known device is not a stranger");
    tokio::time::advance(Duration::from_secs(1)).await;
    let lines = lines_of(|| (0..2).for_each(|_| stranger()));
    assert_eq!(lines[0]["lines_left_out"], 5);
    assert!(lines[1].get("lines_left_out").is_none());
}
