use std::sync::{Arc, Mutex};

use super::*;

/// The log lines of one test.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn end(answered_ms: Option<i64>, reason: EndReason) -> CallEnd {
    CallEnd {
        call: Uuid::from_u128(1),
        caller: UserId(Uuid::from_u128(2)),
        callee: UserId(Uuid::from_u128(3)),
        created_ms: 1_000,
        answered_ms,
        ended_ms: 9_900,
        reason,
        by_agent: false,
        media: MediaKind::Audio,
    }
}

fn audited(end: &CallEnd) -> String {
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // A second subscriber keeps tracing from asking only the thread that meets a log line
    // first, which can be the thread of another test without any subscriber.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    end.audit();
    let bytes = lines.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

/// The whole entry: the ids, the reason, the duration and whether somebody answered.
fn assert_audited(end: &CallEnd, rest: &str) {
    let line = audited(end);
    let (_, entry) = line.split_once(" INFO security: ").expect("the target");
    let ids = "call_id=00000000-0000-0000-0000-000000000001 \
               caller=00000000-0000-0000-0000-000000000002 \
               callee=00000000-0000-0000-0000-000000000003";
    let expected = format!("a call ended event=\"call.ended\" {ids} {rest}\n");
    assert_eq!(entry, expected);
}

#[test]
fn audits_who_called_whom_and_for_how_long_and_nothing_else() {
    assert_audited(
        &end(Some(4_000), EndReason::Completed),
        "reason=\"completed\" duration_s=5 answered=true",
    );
}

#[test]
fn a_call_that_nobody_answered_took_no_time() {
    for reason in [EndReason::Missed, EndReason::Unreachable] {
        let rest = format!("reason=\"{}\" duration_s=0 answered=false", reason.as_str());
        assert_audited(&end(None, reason), &rest);
    }
}
