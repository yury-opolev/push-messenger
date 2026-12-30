//! How far the chat has the program's transcript. What comes later is caught up the next time.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use super::super::lock;
use crate::state::StateFile;

/// How long the bridge is online after an entry before the chat surely has it.
const SENT_AFTER: Duration = Duration::from_secs(5);
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The last entry of a session that the chat has, kept in its state file.
pub struct Progress {
    state: Arc<StateFile>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    is_online: bool,
    /// The entries on their way, oldest first, and since when they could go out.
    waiting: VecDeque<(String, Instant)>,
}

impl Progress {
    pub fn new(state: Arc<StateFile>) -> Arc<Self> {
        Arc::new(Self {
            state,
            inner: Mutex::default(),
        })
    }

    /// The last entry that the chat has.
    pub fn last(&self) -> Option<String> {
        self.state.get().last_entry
    }

    /// Whether messages go out now.
    pub fn set_online(&self, is_online: bool) {
        let mut inner = lock(&self.inner);
        inner.is_online = is_online;
        // What waited while offline goes out only now.
        for (_, since) in &mut inner.waiting {
            *since = Instant::now();
        }
    }

    /// The bridge has the entry `id` and all before it.
    pub(super) fn reached(&self, id: String) {
        lock(&self.inner).waiting.push_back((id, Instant::now()));
    }

    /// Saves what went out, for ever.
    pub async fn keep(&self) {
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            self.save(SENT_AFTER);
        }
    }

    /// At the end, when the bridge had the time to send everything.
    pub fn finish(&self) {
        self.save(Duration::ZERO);
    }

    fn save(&self, after: Duration) {
        let sent = {
            let mut inner = lock(&self.inner);
            let is_online = inner.is_online;
            let out = |(_, since): &&(String, Instant)| is_online && since.elapsed() >= after;
            let count = inner.waiting.iter().take_while(out).count();
            inner.waiting.drain(..count).next_back()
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
    use super::*;
    use crate::test_dir::TestDir;

    fn progress(dir: &TestDir) -> Arc<Progress> {
        let state = StateFile::load(&dir.path().join("state.json")).unwrap();
        Progress::new(Arc::new(state))
    }

    async fn after(seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_entry_counts_once_it_had_time_to_go_out() {
        let dir = TestDir::new();
        let progress = progress(&dir);
        let keeper = Arc::clone(&progress);
        tokio::spawn(async move { keeper.keep().await });
        progress.reached("e1".into());
        after(60).await;
        assert_eq!(progress.last(), None, "offline");
        progress.set_online(true);
        after(3).await;
        assert_eq!(progress.last(), None, "too early");
        after(4).await;
        assert_eq!(progress.last().as_deref(), Some("e1"));
        progress.reached("e2".into());
        after(3).await;
        progress.reached("e3".into());
        after(3).await;
        assert_eq!(progress.last().as_deref(), Some("e2"));
    }

    #[test]
    fn the_end_counts_only_what_went_out() {
        let dir = TestDir::new();
        let progress = progress(&dir);
        progress.reached("e1".into());
        progress.finish();
        assert_eq!(progress.last(), None);
        progress.set_online(true);
        progress.finish();
        assert_eq!(progress.last().as_deref(), Some("e1"));
    }
}
