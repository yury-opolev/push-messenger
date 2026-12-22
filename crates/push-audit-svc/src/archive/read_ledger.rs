//! A read-only view of the ledger, for what reads the trail without draining it.
//!
//! It connects as the drain role and never takes the drain lock or the lease. Every write is
//! refused, so a reader can neither acknowledge rows nor finalize a day.

use async_trait::async_trait;
use push_audit::record::Day;
use sqlx::postgres::PgConnectOptions;

use super::ArchiveError;
use super::ledger::{ChainStart, FinalizedDay, Ledger, PartAck};
use crate::drain::Drain;

pub struct ReadLedger {
    drain: Drain,
}

impl ReadLedger {
    pub async fn connect(options: &PgConnectOptions) -> Result<ReadLedger, ArchiveError> {
        let drain = Drain::connect(options)
            .await
            .map_err(|error| ArchiveError::Ledger(error.to_string()))?;
        Ok(ReadLedger { drain })
    }

    pub async fn close(self) -> Result<(), ArchiveError> {
        self.drain
            .close()
            .await
            .map_err(|error| ArchiveError::Ledger(error.to_string()))
    }
}

fn read_only() -> ArchiveError {
    ArchiveError::Invalid("read-only ledger".into())
}

#[async_trait]
impl Ledger for ReadLedger {
    async fn chain_start(&mut self, shard: u32) -> Result<Option<ChainStart>, ArchiveError> {
        self.drain.chain_start(shard).await
    }

    async fn start_chain(&mut self, _: ChainStart, _: i64) -> Result<ChainStart, ArchiveError> {
        Err(read_only())
    }

    async fn acked_parts(&mut self, shard: u32) -> Result<Vec<(Day, String)>, ArchiveError> {
        self.drain.acked_parts(shard).await
    }

    async fn latest_day(&mut self, shard: u32) -> Result<Option<FinalizedDay>, ArchiveError> {
        self.drain.latest_day(shard).await
    }

    async fn finalized_day(
        &mut self,
        shard: u32,
        day: Day,
    ) -> Result<Option<FinalizedDay>, ArchiveError> {
        self.drain.finalized_day(shard, day).await
    }

    async fn acknowledge(&mut self, _: &PartAck, _: i64) -> Result<(), ArchiveError> {
        Err(read_only())
    }

    async fn finalize(&mut self, _: &FinalizedDay) -> Result<(), ArchiveError> {
        Err(read_only())
    }
}
