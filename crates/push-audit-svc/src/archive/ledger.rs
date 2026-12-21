//! The ledger: PostgreSQL decides which staged parts are acknowledged and which manifest of a
//! day counts. Every decision is taken under the drain lease, so a former drainer can neither
//! acknowledge rows nor finalize a day.

use async_trait::async_trait;
use push_audit::Hash;
use push_audit::record::Day;

use super::ArchiveError;
use super::family_size::FamilySizes;

/// A staged part whose outbox rows can be deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartAck {
    pub shard: u32,
    pub day: Day,
    pub name: String,
    pub outbox: Vec<i64>,
}

/// A finalized day as the ledger records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalizedDay {
    pub shard: u32,
    pub day: Day,
    pub manifest: Hash,
    /// The drain generation that wrote the manifest. It names the manifest object.
    pub generation: i64,
    /// The staged parts the manifest holds.
    pub parts: Vec<String>,
}

/// Where a shard's chain starts: its first day and the genesis that day links to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainStart {
    pub shard: u32,
    pub day: Day,
    pub genesis: Hash,
}

#[async_trait]
pub trait Ledger: Send {
    /// Where the chain of `shard` starts, if it started.
    async fn chain_start(&mut self, shard: u32) -> Result<Option<ChainStart>, ArchiveError>;

    /// Records where the chain of a shard starts, if the lease still has `generation` and no
    /// start is recorded yet. Returns the start that counts.
    async fn start_chain(
        &mut self,
        start: ChainStart,
        generation: i64,
    ) -> Result<ChainStart, ArchiveError>;

    /// The acknowledged parts of `shard` whose days are not finalized, by day and name.
    async fn acked_parts(&mut self, shard: u32) -> Result<Vec<(Day, String)>, ArchiveError>;

    /// The latest finalized day of `shard`.
    async fn latest_day(&mut self, shard: u32) -> Result<Option<FinalizedDay>, ArchiveError>;

    /// The finalized day `day` of `shard`, if it is finalized.
    async fn finalized_day(
        &mut self,
        shard: u32,
        day: Day,
    ) -> Result<Option<FinalizedDay>, ArchiveError>;

    /// Deletes the outbox rows of a chained part, if the lease still has `generation`. A part
    /// of a day that is finalized without it is refused: its rows stay in the outbox.
    async fn acknowledge(&mut self, part: &PartAck, generation: i64) -> Result<(), ArchiveError>;

    /// Records `day` as finalized, if the lease still has its generation and every
    /// acknowledged part of the day is in its manifest. A day recorded already with the same
    /// manifest succeeds; with another one it is refused.
    async fn finalize(&mut self, day: &FinalizedDay) -> Result<(), ArchiveError>;

    /// Records how much of a finalized day each event family takes. A ledger that does not
    /// track sizes ignores it. Recording again replaces the sizes.
    async fn record_sizes(
        &mut self,
        _shard: u32,
        _day: Day,
        _sizes: &FamilySizes,
    ) -> Result<(), ArchiveError> {
        Ok(())
    }
}
