//! Sends the buffered agent actions: a batch every two seconds or at fifty actions, one in
//! flight at a time, the same batch again after a failure.

use std::sync::{Arc, Weak};
use std::time::Duration;

use push_sdk::agent_actions::{AgentActionsOffer, RecordBatch};
use push_sdk::{Client, ConnectionState, SdkError, SendCorrelation};
use tokio::sync::Notify;

use super::{Shared, Trail};

/// How long actions wait for a batch to fill.
const FLUSH_EVERY: Duration = Duration::from_secs(2);
/// Batches one flush sends while actions wait.
const BATCHES_PER_FLUSH: usize = 20;

/// Where the connection stands for agent actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// No connection now: actions wait.
    Offline,
    /// Connected, and the server does not take agent actions.
    Declined,
    Offered(AgentActionsOffer),
}

/// What the trail needs from a connection.
#[async_trait::async_trait]
pub trait Sink: Send + Sync + 'static {
    fn link(&self) -> Link;
    async fn record(&self, batch: RecordBatch) -> Result<(), SdkError>;
    /// The ids the messages sent from now on carry.
    fn stamp(&self, correlation: Option<SendCorrelation>);
}

#[async_trait::async_trait]
impl Sink for Client {
    fn link(&self) -> Link {
        if self.connection_state() != ConnectionState::Connected {
            return Link::Offline;
        }
        self.agent_actions().map_or(Link::Declined, Link::Offered)
    }

    async fn record(&self, batch: RecordBatch) -> Result<(), SdkError> {
        self.record_agent_actions(batch).await
    }

    fn stamp(&self, correlation: Option<SendCorrelation>) {
        self.set_correlation(correlation);
    }
}

/// Sends what waits, if the connection takes it.
pub(super) async fn flush_once(trail: &Trail, sink: &dyn Sink) {
    let offer = match sink.link() {
        Link::Offline => return trail.lock().offline(),
        Link::Declined => return trail.lock().declined(),
        Link::Offered(offer) => offer,
    };
    trail.lock().offered();
    if trail.lock().waiting() {
        return;
    }
    for _ in 0..BATCHES_PER_FLUSH {
        let Some(batch) = trail.lock().next_batch(offer.arguments) else {
            return;
        };
        match sink.record(batch).await {
            Ok(()) => trail.lock().answered(),
            Err(error) => return trail.lock().failed(&error),
        }
    }
}

/// Flushes on the timer, and at once when a batch is full. It ends once every handle of the
/// trail is gone, so a bridge that is dropped lets go of its connection.
pub(super) async fn run(shared: Weak<Shared>, wake: Arc<Notify>) {
    loop {
        tokio::select! {
            () = wake.notified() => {}
            () = tokio::time::sleep(FLUSH_EVERY) => {}
        }
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let trail = Trail { shared };
        let sink = trail.lock().sink.clone();
        if let Some(sink) = sink {
            flush_once(&trail, sink.as_ref()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use push_proto::v1::agent_action::Event;
    use push_sdk::agent_actions::AgentAction;
    use uuid::Uuid;

    use super::*;
    use crate::trail::{End, TurnKey};

    /// A connection that answers as told and keeps what it was sent.
    struct Fake {
        link: Mutex<Link>,
        answers: Mutex<Vec<Result<(), SdkError>>>,
        batches: Mutex<Vec<RecordBatch>>,
        stamped: Mutex<Vec<Option<SendCorrelation>>>,
    }

    impl Fake {
        fn new(link: Link) -> Arc<Self> {
            Arc::new(Self {
                link: Mutex::new(link),
                answers: Mutex::new(Vec::new()),
                batches: Mutex::new(Vec::new()),
                stamped: Mutex::new(Vec::new()),
            })
        }

        fn answer(&self, answer: Result<(), SdkError>) {
            self.answers.lock().unwrap().push(answer);
        }

        fn sent(&self) -> Vec<RecordBatch> {
            self.batches.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl Sink for Fake {
        fn link(&self) -> Link {
            *self.link.lock().unwrap()
        }

        async fn record(&self, batch: RecordBatch) -> Result<(), SdkError> {
            self.batches.lock().unwrap().push(batch);
            let mut answers = self.answers.lock().unwrap();
            if answers.is_empty() {
                Ok(())
            } else {
                answers.remove(0)
            }
        }

        fn stamp(&self, correlation: Option<SendCorrelation>) {
            self.stamped.lock().unwrap().push(correlation);
        }
    }

    fn refusal(code: &str, retryable: bool) -> SdkError {
        SdkError::Server {
            code: code.to_owned(),
            message: String::new(),
            retryable,
            retry_after_s: None,
            action_id: None,
        }
    }

    fn offered(arguments: bool) -> Link {
        Link::Offered(AgentActionsOffer { arguments })
    }

    fn loop_paused(trail: &Trail) {
        trail.loop_paused(push_sdk::ConversationId(Uuid::now_v7()), "turn_limit", 1);
    }

    #[tokio::test]
    async fn idle_agents_report_their_versions_with_an_empty_batch_once_per_connection() {
        let trail = Trail::new();
        trail.set_backend("coda", Some("1.2"));
        let fake = Fake::new(offered(true));

        flush_once(&trail, fake.as_ref()).await;
        flush_once(&trail, fake.as_ref()).await;

        let sent = fake.sent();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].actions.is_empty());
        let versions = sent[0].versions.as_ref().unwrap();
        assert_eq!(versions.backend_name, "coda");
        assert_eq!(versions.backend_version, "1.2");
        assert_eq!(versions.bridge, env!("CARGO_PKG_VERSION"));

        *fake.link.lock().unwrap() = Link::Offline;
        flush_once(&trail, fake.as_ref()).await;
        *fake.link.lock().unwrap() = offered(true);
        flush_once(&trail, fake.as_ref()).await;
        assert_eq!(fake.sent().len(), 2, "a new connection reports again");
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_batch_is_sent_again_with_the_same_id_and_the_actions_after_it() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        flush_once(&trail, fake.as_ref()).await;
        loop_paused(&trail);
        fake.answer(Err(SdkError::Disconnected));

        flush_once(&trail, fake.as_ref()).await;
        loop_paused(&trail);
        tokio::time::advance(Duration::from_secs(3)).await;
        flush_once(&trail, fake.as_ref()).await;

        let sent = fake.sent();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[1].batch_id, sent[2].batch_id);
        assert_eq!(sent[2].actions.len(), 1);
        assert_ne!(
            sent[3].batch_id, sent[2].batch_id,
            "the new action has its own batch"
        );
        assert!(trail.buffered().is_empty());
    }

    #[tokio::test]
    async fn the_server_saying_not_available_clears_the_buffer_and_stops_the_bridge() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        loop_paused(&trail);
        fake.answer(Err(refusal("not_available", false)));

        flush_once(&trail, fake.as_ref()).await;
        loop_paused(&trail);
        flush_once(&trail, fake.as_ref()).await;

        assert_eq!(fake.sent().len(), 1);
        assert!(trail.buffered().is_empty());
    }

    #[tokio::test]
    async fn a_connection_that_does_not_offer_stops_the_bridge_until_it_does() {
        let trail = Trail::new();
        let fake = Fake::new(Link::Declined);
        loop_paused(&trail);

        flush_once(&trail, fake.as_ref()).await;
        loop_paused(&trail);
        assert!(trail.buffered().is_empty());

        *fake.link.lock().unwrap() = offered(true);
        flush_once(&trail, fake.as_ref()).await;
        loop_paused(&trail);
        assert_eq!(trail.buffered().len(), 1);
    }

    #[tokio::test]
    async fn actions_wait_while_offline() {
        let trail = Trail::new();
        let fake = Fake::new(Link::Offline);
        loop_paused(&trail);

        flush_once(&trail, fake.as_ref()).await;

        assert_eq!(trail.buffered().len(), 1);
        assert!(fake.sent().is_empty());
    }

    #[tokio::test]
    async fn a_batch_the_server_refuses_as_invalid_is_dropped_and_counted() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        flush_once(&trail, fake.as_ref()).await;
        loop_paused(&trail);
        loop_paused(&trail);
        fake.answer(Err(refusal("invalid", false)));

        flush_once(&trail, fake.as_ref()).await;
        flush_once(&trail, fake.as_ref()).await;

        let sent = fake.sent();
        assert_eq!(sent.len(), 3);
        assert!(sent[2].actions.is_empty());
        assert_eq!(sent[2].dropped, 2);
    }

    #[tokio::test]
    async fn arguments_stay_out_of_batches_the_server_does_not_keep_them_for() {
        let trail = Trail::new();
        let fake = Fake::new(offered(false));
        let note = crate::trail::ActionNote::of(
            &crate::actions::Action::RequestContact {
                handle: "bob".into(),
            },
            None,
        );
        trail.tool_call(note, &crate::actions::ActionResult::done("ok"), 1);

        flush_once(&trail, fake.as_ref()).await;

        let batch = &fake.sent()[0];
        let Some(Event::ToolCall(call)) = &batch.actions[0].event else {
            panic!("a tool call");
        };
        assert!(call.arguments_json.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_timer_flushes_every_two_seconds_and_a_full_batch_at_once() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        let task = tokio::spawn(run(
            Arc::downgrade(&trail.shared),
            trail.shared.wake.clone(),
        ));
        trail.set_sink(fake.clone());
        tokio::task::yield_now().await;
        loop_paused(&trail);

        tokio::time::sleep(Duration::from_millis(1_900)).await;
        assert!(fake.sent().is_empty());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fake.sent().len(), 1);

        for _ in 0..crate::trail::buffer::BATCH_ACTIONS {
            loop_paused(&trail);
        }
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert_eq!(fake.sent().len(), 2, "no wait for the timer");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_sender_lets_go_of_its_connection_when_the_trail_is_dropped() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        trail.attach(fake.clone());

        drop(trail);
        tokio::time::sleep(2 * FLUSH_EVERY).await;

        assert_eq!(Arc::strong_count(&fake), 1);
    }

    #[tokio::test]
    async fn the_sends_carry_the_ids_of_the_running_turn_and_stop_when_it_ends() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        trail.set_sink(fake.clone());

        trail.turn_started(TurnKey::Owner, None, false, 1);
        let ids = trail.correlation().unwrap();
        trail.turn_ended(TurnKey::Owner, End::Finished, 2);

        let stamped = fake.stamped.lock().unwrap().clone();
        assert_eq!(stamped, vec![Some(ids), None]);
    }

    #[tokio::test]
    async fn a_refused_batch_does_not_make_the_versions_go_out_again() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        loop_paused(&trail);
        fake.answer(Err(refusal("invalid", false)));

        flush_once(&trail, fake.as_ref()).await;
        loop_paused(&trail);
        flush_once(&trail, fake.as_ref()).await;

        let sent = fake.sent();
        assert!(sent[0].versions.is_some());
        assert!(
            sent[1].versions.is_none(),
            "the bad field is not sent again"
        );
        assert_eq!(sent[1].actions.len(), 1, "the trail goes on");
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_batch_waits_longer_each_time_and_honors_retry_after() {
        let trail = Trail::new();
        let fake = Fake::new(offered(true));
        loop_paused(&trail);
        fake.answer(Err(SdkError::Disconnected));
        fake.answer(Err(SdkError::Disconnected));

        flush_once(&trail, fake.as_ref()).await;
        flush_once(&trail, fake.as_ref()).await;
        assert_eq!(fake.sent().len(), 1, "it waits");
        tokio::time::advance(Duration::from_secs(2)).await;
        flush_once(&trail, fake.as_ref()).await;
        tokio::time::advance(Duration::from_secs(3)).await;
        flush_once(&trail, fake.as_ref()).await;
        assert_eq!(fake.sent().len(), 2, "the second wait is longer");
        tokio::time::advance(Duration::from_secs(2)).await;
        flush_once(&trail, fake.as_ref()).await;
        assert_eq!(fake.sent().len(), 3);

        fake.answer(Err(SdkError::Server {
            code: "rate_limited".into(),
            message: String::new(),
            retryable: true,
            retry_after_s: Some(30),
            action_id: None,
        }));
        loop_paused(&trail);
        tokio::time::advance(Duration::from_secs(60)).await;
        flush_once(&trail, fake.as_ref()).await;
        let before = fake.sent().len();
        tokio::time::advance(Duration::from_secs(29)).await;
        flush_once(&trail, fake.as_ref()).await;
        assert_eq!(fake.sent().len(), before);
        tokio::time::advance(Duration::from_secs(2)).await;
        flush_once(&trail, fake.as_ref()).await;
        assert_eq!(fake.sent().len(), before + 1);
    }
    #[test]
    fn the_actions_kept_are_the_protocols_own_messages() {
        let trail = Trail::new();
        loop_paused(&trail);

        let kept: Vec<AgentAction> = trail.buffered();

        assert!(matches!(kept[0].event, Some(Event::LoopPaused(_))));
    }
}
