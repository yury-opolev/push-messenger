//! The same query over the archive: the answer when the hot store is off or cannot serve.
//!
//! It reads each finalized day of the query through the ledger, verified against its
//! manifest, one object at a time, and lets the [`Matcher`] decide each record. A day that
//! is not finalized has no archive objects yet and gives nothing.

use push_audit::Segment;
use push_audit::decode_line;

use super::query::{Matcher, Query};
use crate::archive::finalize::official;
use crate::archive::ledger::{FinalizedDay, Ledger};
use crate::archive::objects::read_object;
use crate::archive::{ArchiveError, Stores};

/// The record lines of `shard` that `query` selects, by day and sequence number.
pub async fn scan(
    stores: &Stores,
    ledger: &mut dyn Ledger,
    shard: u32,
    query: &Query,
) -> Result<Vec<String>, ArchiveError> {
    let mut matcher = Matcher::new(query);
    let mut lines = Vec::new();
    let mut next = Some(query.from);
    while let Some(day) = next.filter(|day| *day <= query.to) {
        next = day.next();
        if let Some(recorded) = ledger.finalized_day(shard, day).await? {
            scan_day(stores, &recorded, &mut matcher, &mut lines).await?;
        }
    }
    Ok(lines)
}

/// Appends the lines of one finalized day that `matcher` selects, read through the ledger's
/// manifest and verified against it.
pub(crate) async fn scan_day(
    stores: &Stores,
    recorded: &FinalizedDay,
    matcher: &mut Matcher,
    lines: &mut Vec<String>,
) -> Result<(), ArchiveError> {
    let manifest = official(stores, recorded).await?;
    let segment = Segment {
        day: recorded.day,
        shard: recorded.shard,
    };
    for listed in &manifest.objects {
        let object = read_object(stores, segment, &listed.name).await?;
        for line in object.text.lines() {
            let chained =
                decode_line(line).map_err(|error| ArchiveError::Invalid(error.to_string()))?;
            if matcher.accept(&chained) {
                lines.push(line.to_string());
            }
        }
    }
    Ok(())
}
