//! The uploads in progress of each account and of each person. An account has at most
//! `uploadsPerUser` of them, which is fewer than the places of this process. A person and all
//! their agents together have at most half of the places of a kind, so others find one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use push_domain::{AttachmentKind, UserId};

use super::AttachmentSettings;

/// Who holds uploads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Holder {
    Account(UserId),
    /// A person with their agents, for images.
    Images(UserId),
    /// The same, for files.
    Files(UserId),
}

type InFlight = Arc<Mutex<HashMap<Holder, u32>>>;

fn counts(in_flight: &InFlight) -> MutexGuard<'_, HashMap<Holder, u32>> {
    in_flight.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone)]
pub(super) struct UploadSlots {
    per_account: u32,
    images_per_person: u32,
    files_per_person: u32,
    in_flight: InFlight,
}

impl UploadSlots {
    pub(super) fn new(settings: Option<&AttachmentSettings>) -> Self {
        let per_account = settings.map_or(1, |set| set.files.receiving.per_user);
        let half = |places: usize| {
            let half = u32::try_from(places / 2).unwrap_or(u32::MAX);
            half.max(per_account)
        };
        Self {
            per_account,
            images_per_person: settings.map_or(1, |set| half(set.max_concurrent_uploads)),
            files_per_person: settings.map_or(1, |set| half(set.files.max_concurrent_uploads)),
            in_flight: Arc::default(),
        }
    }

    /// A slot for an upload of `account`, which is `person` or one of their agents; none while
    /// either has the most in progress.
    pub(super) fn try_acquire(
        &self,
        account: UserId,
        person: UserId,
        kind: AttachmentKind,
    ) -> Option<UploadSlot> {
        let of_person = match kind {
            AttachmentKind::Image => (Holder::Images(person), self.images_per_person),
            AttachmentKind::File => (Holder::Files(person), self.files_per_person),
        };
        let holders = [(Holder::Account(account), self.per_account), of_person];
        let mut counts = counts(&self.in_flight);
        let held = |holder| counts.get(holder).copied().unwrap_or(0);
        if holders.iter().any(|(holder, most)| held(holder) >= *most) {
            return None;
        }
        for (holder, _) in holders {
            *counts.entry(holder).or_default() += 1;
        }
        Some(UploadSlot {
            in_flight: Arc::clone(&self.in_flight),
            holders: holders.map(|(holder, _)| holder),
        })
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        counts(&self.in_flight).is_empty()
    }
}

/// One upload in progress, freed when dropped.
#[derive(Debug)]
pub(super) struct UploadSlot {
    in_flight: InFlight,
    holders: [Holder; 2],
}

impl Drop for UploadSlot {
    fn drop(&mut self) {
        let mut counts = counts(&self.in_flight);
        for holder in &self.holders {
            if let Some(count) = counts.get_mut(holder) {
                *count -= 1;
                if *count == 0 {
                    counts.remove(holder);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachments::LinkKeys;

    fn slots(per_user: u32, files: usize) -> UploadSlots {
        let keys = LinkKeys::build("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=", None);
        let keys = push_credentials::ReloadableSecret::fixed(keys.unwrap());
        let mut settings = AttachmentSettings::new(keys);
        settings.files.receiving.per_user = per_user;
        settings.files.max_concurrent_uploads = files;
        UploadSlots::new(Some(&settings))
    }

    #[test]
    fn an_account_has_two_and_frees_them_on_drop() {
        let slots = slots(2, 8);
        let (alice, bob) = (UserId::new(), UserId::new());
        let take = |user| slots.try_acquire(user, user, AttachmentKind::File);
        let first = take(alice).unwrap();
        let second = take(alice).unwrap();
        assert!(take(alice).is_none());
        let other = take(bob).unwrap();
        drop(first);
        let third = take(alice).unwrap();
        drop((second, third, other));
        assert!(slots.is_empty());
    }

    #[test]
    fn a_person_has_half_of_the_places_and_never_less_than_an_account() {
        for (per_user, files, most) in [(2, 9, 4), (2, 3, 2), (1, 2, 1), (1, 64, 32)] {
            let slots = slots(per_user, files);
            let person = UserId::new();
            let take = |_| slots.try_acquire(UserId::new(), person, AttachmentKind::File);
            let held: Vec<UploadSlot> = (0..files).map_while(take).collect();
            assert_eq!(held.len(), most, "{per_user} of {files}");
        }
    }
}
