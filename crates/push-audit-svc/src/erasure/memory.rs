use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use push_audit::Label;
use push_audit::record::Timestamp;
use push_blob::keys::{Dek, KeyWrapper};
use uuid::Uuid;

use super::{DataKeys, Destruction, KeyError, KeyId, KeyState, Month, generate, throwaway, unwrap};

/// The key of a row: subject, month and generation.
type Slot = (Uuid, Month, u32);

#[derive(Default)]
struct State {
    live: BTreeMap<Slot, String>,
    destroyed: BTreeMap<Slot, Gone>,
}

struct Gone {
    at: Timestamp,
    reason: String,
    recorded: bool,
}

/// Data keys in memory, for tests and for a service that is not restarted between them.
pub struct MemoryKeys {
    wrapper: Arc<dyn KeyWrapper>,
    state: Mutex<State>,
}

impl MemoryKeys {
    pub fn new(wrapper: Arc<dyn KeyWrapper>) -> MemoryKeys {
        MemoryKeys {
            wrapper,
            state: Mutex::new(State::default()),
        }
    }

    fn latest(&self, subject: Uuid, month: Month) -> (Option<(u32, String)>, u32) {
        let state = self.state.lock().unwrap();
        let range = (subject, month, 0)..=(subject, month, u32::MAX);
        let live = state
            .live
            .range(range.clone())
            .next_back()
            .map(|(slot, text)| (slot.2, text.clone()));
        let past = state
            .destroyed
            .range(range)
            .next_back()
            .map_or(0, |(slot, _)| slot.2);
        (live, past)
    }
}

#[async_trait]
impl DataKeys for MemoryKeys {
    async fn current(&self, subject: Uuid, month: Month) -> Result<(KeyId, Dek), KeyError> {
        let (live, past) = self.latest(subject, month);
        let (generation, text) = match live {
            Some(found) => found,
            None => {
                let (_, text) = generate(self.wrapper.as_ref()).await?;
                let generation = past + 1;
                let mut state = self.state.lock().unwrap();
                let held = state
                    .live
                    .entry((subject, month, generation))
                    .or_insert(text);
                (generation, held.clone())
            }
        };
        let key = unwrap(self.wrapper.as_ref(), &text).await?;
        Ok((
            KeyId {
                subject,
                month,
                generation,
            },
            key,
        ))
    }

    async fn key_for(
        &self,
        subject: Uuid,
        month: Month,
        at: Timestamp,
    ) -> Result<(KeyId, Dek), KeyError> {
        let after = {
            let state = self.state.lock().unwrap();
            let range = (subject, month, 0)..=(subject, month, u32::MAX);
            let late = state
                .destroyed
                .range(range)
                .filter(|(_, gone)| gone.at >= at);
            late.map(|(slot, _)| slot.2).max()
        };
        match after {
            Some(generation) => throwaway(subject, month, generation),
            None => self.current(subject, month).await,
        }
    }

    async fn find(&self, id: &KeyId) -> Result<KeyState, KeyError> {
        let slot = (id.subject, id.month, id.generation);
        let live = {
            let state = self.state.lock().unwrap();
            if let Some(gone) = state.destroyed.get(&slot) {
                return Ok(KeyState::Destroyed {
                    at: gone.at,
                    reason: gone.reason.clone(),
                });
            }
            state.live.get(&slot).cloned()
        };
        match live {
            Some(text) => Ok(KeyState::Live(unwrap(self.wrapper.as_ref(), &text).await?)),
            None => Ok(KeyState::Missing),
        }
    }

    async fn months(&self, subject: Uuid, through: Month) -> Result<Vec<Month>, KeyError> {
        let state = self.state.lock().unwrap();
        let live = state
            .live
            .range((subject, Month::MIN, 0)..=(subject, through, u32::MAX));
        let mut months: Vec<Month> = live.map(|(slot, _)| slot.1).collect();
        months.dedup();
        Ok(months)
    }

    async fn destroy(
        &self,
        subject: Uuid,
        through: Month,
        keep: &BTreeSet<Month>,
        reason: &Label,
    ) -> Result<Vec<Month>, KeyError> {
        let mut state = self.state.lock().unwrap();
        let slots: Vec<Slot> = state
            .live
            .range((subject, Month::MIN, 0)..=(subject, through, u32::MAX))
            .map(|(slot, _)| *slot)
            .filter(|slot| !keep.contains(&slot.1))
            .collect();
        let mut months = Vec::new();
        for slot in slots {
            state.live.remove(&slot);
            let at = Timestamp(Utc::now());
            let gone = Gone {
                at,
                reason: reason.to_string(),
                recorded: false,
            };
            state.destroyed.insert(slot, gone);
            if months.last() != Some(&slot.1) {
                months.push(slot.1);
            }
        }
        Ok(months)
    }

    async fn subjects_through(&self, through: Month) -> Result<Vec<Uuid>, KeyError> {
        let state = self.state.lock().unwrap();
        let mut subjects: Vec<Uuid> = state
            .live
            .keys()
            .filter(|slot| slot.1 <= through)
            .map(|slot| slot.0)
            .collect();
        subjects.dedup();
        Ok(subjects)
    }

    async fn unrecorded(&self) -> Result<Vec<Destruction>, KeyError> {
        let state = self.state.lock().unwrap();
        let mut found: BTreeMap<(Uuid, String), Vec<Month>> = BTreeMap::new();
        for (slot, gone) in state.destroyed.iter().filter(|(_, gone)| !gone.recorded) {
            let months = found.entry((slot.0, gone.reason.clone())).or_default();
            if months.last() != Some(&slot.1) {
                months.push(slot.1);
            }
        }
        Ok(found
            .into_iter()
            .map(|((subject, reason), months)| Destruction {
                subject,
                months,
                reason,
            })
            .collect())
    }

    async fn mark_recorded(&self, subject: Uuid, months: &[Month]) -> Result<(), KeyError> {
        let mut state = self.state.lock().unwrap();
        for (slot, gone) in state.destroyed.iter_mut() {
            if slot.0 == subject && months.contains(&slot.1) {
                gone.recorded = true;
            }
        }
        Ok(())
    }
}
