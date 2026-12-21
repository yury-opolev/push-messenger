//! The live feed: the drain hands each staged batch to the hot store, and never waits for it.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use push_audit::record::Timestamp;
use push_audit_svc::hot::{HotError, HotLine, HotWriter, LoadedDay};

use crate::common::{memory, queued, resume, staged_lines};

/// A hot writer that keeps what it is given, or refuses it.
struct RecordingHot {
    lines: Mutex<Vec<HotLine>>,
    refuse: bool,
}

#[async_trait]
impl HotWriter for RecordingHot {
    async fn insert(&self, lines: &[HotLine]) -> Result<(), HotError> {
        if self.refuse {
            return Err(HotError::Disabled);
        }
        self.lines.lock().unwrap().extend_from_slice(lines);
        Ok(())
    }

    async fn mark_loaded(&self, _: &LoadedDay) -> Result<(), HotError> {
        Ok(())
    }
}

fn hot(refuse: bool) -> Arc<RecordingHot> {
    Arc::new(RecordingHot {
        lines: Mutex::new(Vec::new()),
        refuse,
    })
}

#[tokio::test]
async fn a_batch_is_fed_to_the_hot_store_as_it_is_staged() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let now = Timestamp(chrono::Utc::now());
    let recording = hot(false);
    let archive = resume(&memory.stores, &mut ledger, &now.day().to_string(), 1).await;
    let mut archive = archive.with_hot(recording.clone());

    archive.append(queued(1..4), now).await.unwrap();

    let fed: Vec<String> = recording
        .lines
        .lock()
        .unwrap()
        .iter()
        .map(|line| line.text.clone())
        .collect();
    assert_eq!(fed.len(), 3);
    assert_eq!(fed, staged_lines(&memory.stores).await.unwrap());
}

#[tokio::test]
async fn a_hot_store_that_fails_neither_fails_the_batch_nor_holds_back_its_acknowledgement() {
    let memory = memory();
    let mut ledger = memory.ledger.clone();
    let now = Timestamp(chrono::Utc::now());
    let archive = resume(&memory.stores, &mut ledger, &now.day().to_string(), 1).await;
    let mut archive = archive.with_hot(hot(true));

    let part = archive.append(queued(1..4), now).await.unwrap();

    assert_eq!(part.unwrap().outbox, [1, 2, 3]);
    assert_eq!(staged_lines(&memory.stores).await.unwrap().len(), 3);
}
