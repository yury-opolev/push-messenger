//! What the log says about a pass.

use std::io::Write;
use std::sync::Mutex;

use super::*;

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn logged(report: &Report) -> String {
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || report.log());
    let bytes = lines.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn a_quiet_pass_logs_one_line_without_a_warning() {
    let log = logged(&Report::default());

    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("the retention pass is done"), "{log}");
    assert!(log.contains("is_complete=true"), "{log}");
}

#[test]
fn each_thing_that_went_wrong_is_a_warning_with_its_reason() {
    let report = Report {
        hold_failed: Some("no list".into()),
        keys_waiting: Some("no fresh list".into()),
        hold_refused: Some("no right".into()),
        holds: HoldCounts {
            own: 1,
            refused: 1,
            not_own: 7,
        },
        ..Report::default()
    };

    let log = logged(&report);

    for part in ["no list", "no fresh list", "no right", "versions=7"] {
        let line = log.lines().find(|line| line.contains(part)).unwrap();
        assert!(line.contains("WARN"), "{line}");
    }
    assert!(log.contains("is_complete=false"), "{log}");
}
