//! What a forwarding sink keeps count of, and its lines on the metrics page.
//!
//! Losing lines is not recorded in the trail: the copy is not the system of record. It shows
//! here and in a warning in the log, at most once a minute for each sink.

use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::queue::Lane;

/// How often a sink may warn about lost lines.
const WARNING_EVERY: Duration = Duration::from_secs(60);

/// The counters of one sink.
#[derive(Default)]
pub struct LaneStats {
    sent: AtomicU64,
    dropped: AtomicU64,
    rejected: AtomicU64,
    in_flight: AtomicU64,
    last_warning: Mutex<Option<Instant>>,
}

impl LaneStats {
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    pub(super) fn set_in_flight(&self, lines: u64) {
        self.in_flight.store(lines, Ordering::Relaxed);
    }

    /// The lines of the batch in flight, which are no longer in flight after this.
    pub(super) fn take_in_flight(&self) -> u64 {
        self.in_flight.swap(0, Ordering::Relaxed)
    }

    pub(super) fn add_sent(&self, lines: u64) {
        self.sent.fetch_add(lines, Ordering::Relaxed);
    }

    pub(super) fn add_dropped(&self, lines: u64) {
        self.dropped.fetch_add(lines, Ordering::Relaxed);
    }

    pub(super) fn add_rejected(&self, lines: u64) {
        self.rejected.fetch_add(lines, Ordering::Relaxed);
    }

    /// Counts lines that did not fit in the queue and warns when a warning is due.
    pub(super) fn drop_lines(&self, sink: &str, lines: u64) {
        self.add_dropped(lines);
        let mut last = self.last_warning.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|at| at.elapsed() >= WARNING_EVERY) {
            *last = Some(Instant::now());
            tracing::warn!(
                sink,
                dropped = self.dropped(),
                "a forwarding sink lost record lines"
            );
        }
    }
}

/// One metric: its name, help, type and the number it takes from a sink.
struct Family {
    name: &'static str,
    help: &'static str,
    kind: &'static str,
    value: fn(&Lane) -> u64,
}

const FAMILIES: [Family; 4] = [
    Family {
        name: "push_audit_forward_sent_total",
        help: "Record lines a forwarding sink took.",
        kind: "counter",
        value: |lane| lane.stats().sent(),
    },
    Family {
        name: "push_audit_forward_dropped_total",
        help: "Record lines a forwarding sink lost: a full queue or an end of the run.",
        kind: "counter",
        value: |lane| lane.stats().dropped(),
    },
    Family {
        name: "push_audit_forward_rejected_total",
        help: "Record lines a forwarding sink refused for good.",
        kind: "counter",
        value: |lane| lane.stats().rejected(),
    },
    Family {
        name: "push_audit_forward_queue",
        help: "Record lines that wait for a forwarding sink.",
        kind: "gauge",
        value: |lane| lane.queued() as u64,
    },
];

/// The page of counters and queue depths of `lanes`.
pub fn render(lanes: &[Lane]) -> String {
    if lanes.is_empty() {
        return String::new();
    }
    let mut page = String::new();
    for family in &FAMILIES {
        let Family {
            name,
            help,
            kind,
            value,
        } = family;
        let _ = writeln!(page, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for lane in lanes {
            let _ = writeln!(page, "{name}{{sink=\"{}\"}} {}", lane.name, value(lane));
        }
    }
    page
}
