use std::collections::VecDeque;
use std::sync::Mutex;

use tokio::time::timeout;

use super::*;

/// A transport that answers from a script, then with `Sent`, and keeps what it was given.
struct Scripted {
    answers: Mutex<VecDeque<Delivery>>,
    delivered: Mutex<Vec<Vec<String>>>,
}

impl Scripted {
    fn new(answers: &[Delivery]) -> Arc<Scripted> {
        Arc::new(Scripted {
            answers: Mutex::new(answers.iter().copied().collect()),
            delivered: Mutex::new(Vec::new()),
        })
    }

    fn lines(&self) -> Vec<String> {
        self.delivered
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .cloned()
            .collect()
    }
}

#[async_trait]
impl Transport for Scripted {
    async fn deliver(&self, lines: &[Arc<str>]) -> Delivery {
        let answer = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Delivery::Sent);
        if answer == Delivery::Sent {
            let text = lines.iter().map(|line| line.to_string()).collect();
            self.delivered.lock().unwrap().push(text);
        }
        answer
    }
}

/// A transport that never answers.
struct Silent;

#[async_trait]
impl Transport for Silent {
    async fn deliver(&self, _: &[Arc<str>]) -> Delivery {
        std::future::pending().await
    }
}

fn lines(range: std::ops::Range<usize>) -> Vec<Arc<str>> {
    range
        .map(|number| Arc::from(format!("line {number}")))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_drops_the_newest_lines_and_counts_them_without_waiting() {
    let (lane, _task) = Lane::start("test-0", Arc::new(Silent), CancellationToken::new());

    lane.offer(&lines(0..QUEUE_LINES + 1));

    assert_eq!(lane.stats().dropped(), 1);
    assert_eq!(lane.queued(), QUEUE_LINES);
}

#[tokio::test(start_paused = true)]
async fn a_batch_that_must_be_retried_waits_and_then_arrives_in_order() {
    let transport = Scripted::new(&[Delivery::Retry, Delivery::Retry]);
    let (lane, _task) = Lane::start("test-0", transport.clone(), CancellationToken::new());

    lane.offer(&lines(0..3));
    lane.offer(&lines(3..5));
    tokio::time::sleep(Duration::from_secs(30)).await;

    let expected: Vec<String> = (0..5).map(|number| format!("line {number}")).collect();
    assert_eq!(transport.lines(), expected);
    assert_eq!(lane.stats().sent(), 5);
    assert_eq!(lane.stats().dropped(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_batch_that_is_refused_for_good_is_dropped_and_counted() {
    let transport = Scripted::new(&[Delivery::Rejected]);
    let (lane, _task) = Lane::start("test-0", transport.clone(), CancellationToken::new());

    lane.offer(&lines(0..2));
    tokio::time::sleep(Duration::from_secs(3)).await;
    lane.offer(&lines(2..3));
    tokio::time::sleep(Duration::from_secs(3)).await;

    assert_eq!(lane.stats().rejected(), 2);
    assert_eq!(lane.stats().sent(), 1);
    assert_eq!(transport.lines(), ["line 2"]);
}

#[tokio::test(start_paused = true)]
async fn the_shutdown_sends_what_is_queued() {
    let transport = Scripted::new(&[]);
    let shutdown = CancellationToken::new();
    let (lane, _task) = Lane::start("test-0", transport.clone(), shutdown.clone());
    lane.offer(&lines(0..3));
    shutdown.cancel();

    tokio::time::sleep(Duration::from_secs(1)).await;

    assert_eq!(transport.lines().len(), 3);
    assert_eq!(lane.stats().sent(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_sink_that_never_answers_cannot_hold_the_shutdown_for_more_than_five_seconds() {
    let shutdown = CancellationToken::new();
    let (sender, receiver) = mpsc::channel(4);
    let stats = Arc::new(LaneStats::default());
    sender.send(Arc::from("line")).await.unwrap();
    sender.send(Arc::from("line")).await.unwrap();
    shutdown.cancel();

    let ended = timeout(
        Duration::from_secs(6),
        run(receiver, Arc::new(Silent), stats.clone(), shutdown),
    )
    .await;

    assert!(ended.is_ok());
    assert_eq!(stats.dropped(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_during_a_retry_gives_the_batch_up_and_counts_it() {
    let transport = Scripted::new(&[Delivery::Retry, Delivery::Retry, Delivery::Retry]);
    let shutdown = CancellationToken::new();
    let (lane, _task) = Lane::start("test-0", transport, shutdown.clone());
    lane.offer(&lines(0..2));
    tokio::time::sleep(Duration::from_millis(2_500)).await;

    shutdown.cancel();
    tokio::time::sleep(Duration::from_secs(1)).await;

    assert_eq!(lane.stats().dropped(), 2);
}

#[test]
fn the_pause_before_a_new_attempt_grows_from_one_second_to_one_minute() {
    assert_eq!(backoff(0), Duration::from_secs(1));
    for attempt in 0..40 {
        let pause = backoff(attempt);
        assert!(
            pause >= Duration::from_secs(1) && pause <= Duration::from_secs(60),
            "{pause:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_batch_ends_at_five_hundred_lines() {
    let (sender, mut receiver) = mpsc::channel(1_000);
    for line in lines(0..501) {
        sender.send(line).await.unwrap();
    }

    let batch = next_batch(&mut receiver, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(batch.len(), 500);
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_a_batch_is_being_collected_sends_it_at_once() {
    let transport = Scripted::new(&[]);
    let stop = CancellationToken::new();
    let (lane, task) = Lane::start("test-0", transport.clone(), stop.clone());
    lane.offer(&lines(0..3));
    tokio::time::sleep(Duration::from_millis(100)).await;

    stop.cancel();
    timeout(Duration::from_millis(500), task)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(transport.lines().len(), 3);
    assert_eq!(lane.stats().sent(), 3);
    assert_eq!(lane.stats().dropped(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_a_pause_before_a_new_attempt_hands_the_batch_to_the_flush() {
    let transport = Scripted::new(&[Delivery::Retry]);
    let stop = CancellationToken::new();
    let (lane, task) = Lane::start("test-0", transport.clone(), stop.clone());
    lane.offer(&lines(0..2));
    tokio::time::sleep(Duration::from_millis(2_500)).await;

    stop.cancel();
    task.await.unwrap();

    assert_eq!(transport.lines(), ["line 0", "line 1"]);
    assert_eq!(lane.stats().sent(), 2);
    assert_eq!(lane.stats().dropped(), 0);
}
