//! What the tests of this binary log.

use std::io;
use std::sync::{Arc, Mutex, OnceLock};

/// The log lines of every test of this binary, as JSON.
pub(super) fn logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        // Everything at TRACE, through the gateway's own filter as `init_logging` uses it.
        let _ = tracing_subscriber::fmt()
            .json()
            .with_env_filter(push_gateway::log_filter(
                tracing_subscriber::EnvFilter::new("trace"),
            ))
            .with_writer(move || Captured(Arc::clone(&writer)))
            .try_init();
        buffer
    })
}

struct Captured(Arc<Mutex<Vec<u8>>>);

impl io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
