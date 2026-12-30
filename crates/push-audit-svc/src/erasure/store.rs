use std::collections::BTreeSet;

use async_trait::async_trait;
use push_audit::Label;
use push_audit::record::Timestamp;
use push_blob::keys::Dek;
use uuid::Uuid;

use super::{KeyError, KeyId, KeyState, Month};

/// A key destruction that is not yet written to the trail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destruction {
    pub subject: Uuid,
    pub months: Vec<Month>,
    pub reason: String,
}

/// The data keys of accounts, one for each account and month.
#[async_trait]
pub trait DataKeys: Send + Sync {
    /// The key to seal a record of `subject` in `month`. The same key is returned until it is
    /// destroyed. A key made after a destruction has the next generation.
    async fn current(&self, subject: Uuid, month: Month) -> Result<(KeyId, Dek), KeyError>;

    /// The key to seal a record of `subject` that occurred at `at`. It is [`DataKeys::current`],
    /// unless the keys of that month were destroyed after `at`. The record was queued before the
    /// destruction, so it must not become readable again: it gets a key that is never stored, and
    /// the name of the destroyed generation.
    async fn key_for(
        &self,
        subject: Uuid,
        month: Month,
        at: Timestamp,
    ) -> Result<(KeyId, Dek), KeyError>;

    /// What the store knows of the key `id`.
    async fn find(&self, id: &KeyId) -> Result<KeyState, KeyError>;

    /// The months up to and including `through` in which `subject` has a live key.
    async fn months(&self, subject: Uuid, through: Month) -> Result<Vec<Month>, KeyError>;

    /// Destroys every key of `subject` up to and including `through`, except those of the months
    /// in `keep`, and returns the months that had a key. The destruction is kept for the trail, not yet written to it.
    async fn destroy(
        &self,
        subject: Uuid,
        through: Month,
        keep: &BTreeSet<Month>,
        reason: &Label,
    ) -> Result<Vec<Month>, KeyError>;

    /// The subjects that hold a live key of a month up to and including `through`.
    async fn subjects_through(&self, through: Month) -> Result<Vec<Uuid>, KeyError>;

    /// The destructions that are not yet written to the trail, for each subject and reason.
    async fn unrecorded(&self) -> Result<Vec<Destruction>, KeyError>;

    /// Marks the destruction of `months` of `subject` as written to the trail.
    async fn mark_recorded(&self, subject: Uuid, months: &[Month]) -> Result<(), KeyError>;
}
