//! How far the chat has the program's transcript. What comes later is caught up the next time.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use super::super::lock;
use crate::state::StateFile;

/// How long the bridge may need until what belongs to an entry is on its way.
const QUEUED_AFTER: Duration = Duration::from_secs(5);
const LOOK_EVERY: Duration = Duration::from_secs(1);

type IsSent = Box<dyn Fn() -> bool + Send + Sync>;

/// The last entry of a session that the chat has, kept in its state file.
pub struct Progress {
    state: Arc<StateFile>,
    /// Whether the server has everything that was sent.
    is_sent: IsSent,
    /// The entries on their way, oldest first, and when the bridge got them. `None`: the chat
    /// misses something, so nothing later counts in this run.
    waiting: Mutex<Option<VecDeque<(String, Instant)>>>,
}

impl Progress {
    pub fn new(state: Arc<StateFile>, is_sent: IsSent) -> Arc<Self> {
        Arc::new(Self {
            state,
            is_sent,
            waiting: Mutex::new(Some(VecDeque::new())),
        })
    }

    /// The last entry that the chat has.
    pub fn last(&self) -> Option<String> {
        self.state.get().last_entry
    }

    /// The bridge has the entry `id` and all before it.
    pub(super) fn reached(&self, id: String) {
        if let Some(waiting) = lock(&self.waiting).as_mut() {
            waiting.push_back((id, Instant::now()));
        }
    }

    /// The chat misses entries. The next run asks for them again.
    pub(super) fn stay(&self) {
        *lock(&self.waiting) = None;
    }

    /// Saves what the server has, for ever.
    pub async fn keep(&self) {
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            self.save(QUEUED_AFTER);
        }
    }

    /// At the end, when the bridge had the time to queue everything.
    pub fn finish(&self) {
        self.save(Duration::ZERO);
    }

    fn save(&self, after: Duration) {
        if !(self.is_sent)() {
            return;
        }
        let sent = {
            let mut waiting = lock(&self.waiting);
            let Some(waiting) = waiting.as_mut() else {
                return;
            };
            let is_out = |(_, since): &&(String, Instant)| since.elapsed() >= after;
            let count = waiting.iter().take_while(is_out).count();
            waiting.drain(..count).next_back()
        };
        if let Some((id, _)) = sent
            && let Err(error) = self.state.update(|state| state.last_entry = Some(id))
        {
            tracing::warn!(event = "progress_not_saved", reason = %error);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::test_dir::TestDir;

    /// The progress, and the switch that says whether the server has everything.
    fn progress(dir: &TestDir) -> (Arc<Progress>, Arc<AtomicBool>) {
        let state = StateFile::load(&dir.path().join("state.json")).unwrap();
        let sent = Arc::new(AtomicBool::new(false));
        let is_sent = Arc::clone(&sent);
        let is_sent = Box::new(move || is_sent.load(Ordering::SeqCst));
        (Progress::new(Arc::new(state), is_sent), sent)
    }

    async fn after(seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_entry_counts_once_the_server_has_it() {
        let dir = TestDir::new();
        let (progress, sent) = progress(&dir);
        let keeper = Arc::clone(&progress);
        tokio::spawn(async move { keeper.keep().await });
        progress.reached("e1".into());
        after(60).await;
        assert_eq!(progress.last(), None, "still in the outbox");
        sent.store(true, Ordering::SeqCst);
        after(2).await;
        assert_eq!(progress.last().as_deref(), Some("e1"));
        progress.reached("e2".into());
        after(3).await;
        assert_eq!(progress.last().as_deref(), Some("e1"), "too early");
        progress.reached("e3".into());
        after(3).await;
        assert_eq!(progress.last().as_deref(), Some("e2"));
    }

    #[test]
    fn the_end_counts_only_what_the_server_has() {
        let dir = TestDir::new();
        let (progress, sent) = progress(&dir);
        progress.reached("e1".into());
        progress.finish();
        assert_eq!(progress.last(), None);
        sent.store(true, Ordering::SeqCst);
        progress.finish();
        assert_eq!(progress.last().as_deref(), Some("e1"));
        progress.stay();
        progress.reached("e2".into());
        progress.finish();
        assert_eq!(progress.last().as_deref(), Some("e1"));
    }
}
