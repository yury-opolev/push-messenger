//! How many messages went to the push services, and what became of them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use super::endpoint::PushService;
use super::send::Outcome;

/// Stands for a push service or a status where there is none.
const NONE: &str = "none";

/// What a push is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum About {
    Calls,
    Messages,
    /// A session waits for the answer of its owner.
    SessionQuestions,
    /// A session ended its work.
    SessionFinished,
}

impl About {
    /// The label in the metrics, and the kind of a payload about a message or a session.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Calls => "call",
            Self::Messages => "message",
            Self::SessionQuestions => "session_question",
            Self::SessionFinished => "session_finished",
        }
    }
}

/// The labels of one line: what it is about, the push service, the outcome and the class of the
/// status.
type Labels = [&'static str; 4];

/// Counts by kind, service, outcome and class of the status, and by nothing that could name a
/// person, a device, a call or a conversation.
#[derive(Debug, Default)]
pub(crate) struct PushCounters(Mutex<BTreeMap<Labels, u64>>);

impl PushCounters {
    /// A message for `service` had this outcome.
    pub(crate) fn sent(&self, about: About, service: PushService, outcome: Outcome) {
        let (outcome, status) = (outcome.name(), outcome.status_class());
        self.add([about.name(), service.name(), outcome, status]);
    }

    /// Messages were not made at all, for the reason `outcome`.
    pub(crate) fn left_out(&self, about: About, outcome: &'static str) {
        self.add([about.name(), NONE, outcome, NONE]);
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
        for ([kind, service, outcome, status], count) in counts.iter() {
            let _ = writeln!(
                out,
                "push_web_push_messages_total{{kind=\"{kind}\",service=\"{service}\",\
                 outcome=\"{outcome}\",status=\"{status}\"}} {count}"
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
    fn it_counts_by_kind_service_outcome_and_status() {
        let counters = PushCounters::default();
        counters.sent(About::Calls, PushService::Google, Outcome::Accepted);
        counters.sent(About::Calls, PushService::Google, Outcome::Accepted);
        counters.sent(About::Calls, PushService::Apple, Outcome::Gone);
        counters.sent(About::Messages, PushService::Google, Outcome::Accepted);
        counters.left_out(About::Messages, "capped");

        let lines = counters.render();

        assert_eq!(
            lines.lines().skip(2).collect::<Vec<_>>(),
            [
                "push_web_push_messages_total{kind=\"call\",service=\"apple\",outcome=\"gone\",status=\"4xx\"} 1",
                "push_web_push_messages_total{kind=\"call\",service=\"google\",outcome=\"accepted\",status=\"2xx\"} 2",
                "push_web_push_messages_total{kind=\"message\",service=\"google\",outcome=\"accepted\",status=\"2xx\"} 1",
                "push_web_push_messages_total{kind=\"message\",service=\"none\",outcome=\"capped\",status=\"none\"} 1",
            ]
        );
    }
}
