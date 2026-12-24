//! How many messages went to the push services, and what became of them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use super::endpoint::PushService;
use super::send::Outcome;

/// Stands for a push service or a status where there is none.
const NONE: &str = "none";

/// The labels of one line: the push service, the outcome and the class of the status.
type Labels = (&'static str, &'static str, &'static str);

/// Counts by service, outcome and class of the status, and by nothing that could name a person,
/// a device or a call.
#[derive(Debug, Default)]
pub(crate) struct PushCounters(Mutex<BTreeMap<Labels, u64>>);

impl PushCounters {
    /// A message for `service` had this outcome.
    pub(crate) fn sent(&self, service: PushService, outcome: Outcome) {
        self.add((service.name(), outcome.name(), outcome.status_class()));
    }

    /// Messages were not made at all, for the reason `outcome`.
    pub(crate) fn left_out(&self, outcome: &'static str) {
        self.add((NONE, outcome, NONE));
    }

    fn add(&self, labels: Labels) {
        let mut counts = self.0.lock().expect("push counters lock");
        *counts.entry(labels).or_default() += 1;
    }

    /// The family in the Prometheus text format. Nothing before the first message, so a server
    /// with web push off shows no trace of it.
    pub(crate) fn render(&self) -> String {
        let counts = self.0.lock().expect("push counters lock");
        let mut out = String::new();
        if counts.is_empty() {
            return out;
        }
        out.push_str("# HELP push_web_push_messages_total Web push messages, by outcome.\n");
        out.push_str("# TYPE push_web_push_messages_total counter\n");
        for ((service, outcome, status), count) in counts.iter() {
            let _ = writeln!(
                out,
                "push_web_push_messages_total{{service=\"{service}\",outcome=\"{outcome}\",\
                 status=\"{status}\"}} {count}"
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_shows_nothing_before_the_first_message() {
        assert_eq!(PushCounters::default().render(), "");
    }

    #[test]
    fn it_counts_by_service_outcome_and_status() {
        let counters = PushCounters::default();
        counters.sent(PushService::Google, Outcome::Accepted);
        counters.sent(PushService::Google, Outcome::Accepted);
        counters.sent(PushService::Apple, Outcome::Gone);
        counters.left_out("capped");

        let lines = counters.render();

        assert_eq!(
            lines.lines().skip(2).collect::<Vec<_>>(),
            [
                "push_web_push_messages_total{service=\"apple\",outcome=\"gone\",status=\"4xx\"} 1",
                "push_web_push_messages_total{service=\"google\",outcome=\"accepted\",status=\"2xx\"} 2",
                "push_web_push_messages_total{service=\"none\",outcome=\"capped\",status=\"none\"} 1",
            ]
        );
    }
}
