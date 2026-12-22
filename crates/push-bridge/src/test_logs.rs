//! The log lines of one test.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::Dispatch;
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::EnvFilter;

/// Takes the log lines of this thread while it lives.
///
/// With only one subscriber alive, tracing asks the thread that meets a log line first
/// whether anybody wants it. Another test's thread has none, and its "never" would be
/// kept for all threads. A second subscriber makes tracing ask every one of them.
pub(crate) struct CapturedLogs {
    lines: Lines,
    _guard: DefaultGuard,
    _second: Dispatch,
}

impl CapturedLogs {
    /// From now on, what this thread logs at `level` and above.
    pub(crate) fn start(level: &str) -> Self {
        let lines = Lines::default();
        let writer = lines.clone();
        let make = move || writer.clone();
        let second = crate::logging::subscriber(io::sink, EnvFilter::new(level));
        let second = Dispatch::new(second);
        let subscriber = crate::logging::subscriber(make, EnvFilter::new(level));
        let guard = tracing::subscriber::set_default(subscriber);
        // A line that another thread was meeting meanwhile may still be kept as "never":
        // ask again once that is over.
        std::thread::sleep(Duration::from_millis(50));
        tracing::callsite::rebuild_interest_cache();
        Self {
            lines,
            _guard: guard,
            _second: second,
        }
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8(self.lines.0.lock().unwrap().clone()).unwrap()
    }
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The first thread to meet a log line decides whether it is wanted, unless tracing knows
/// of more than one subscriber. A thread of another test has none.
#[test]
fn a_line_first_met_by_a_thread_without_the_capture_is_still_captured() {
    fn log_the_line() {
        tracing::info!(event = "met_elsewhere_first");
    }
    let logs = CapturedLogs::start("info");
    std::thread::spawn(log_the_line).join().unwrap();
    log_the_line();
    let text = logs.text();
    assert!(text.contains("met_elsewhere_first"), "{text}");
}
