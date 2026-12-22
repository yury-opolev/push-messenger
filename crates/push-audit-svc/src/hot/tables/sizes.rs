//! How big the hot lines are: the bytes of a day, and the bytes and records of each family.
//! Each entity carries its kind and size, so the sums read no line.

use push_audit::record::Day;

use super::TableHot;
use super::layout::{Month, generation_range, month_tables};
use super::store::Filter;
use crate::archive::family_size::{FamilySizes, family_name};
use crate::hot::HotError;

impl TableHot {
    /// The kind and the bytes of each line of the day's generation.
    pub(super) async fn line_sizes(
        &self,
        day: Day,
        generation: u32,
    ) -> Result<Vec<(String, u64)>, HotError> {
        let (from, to) = generation_range(day, generation);
        let filter = Filter::new()
            .partition_range(&from, &to)
            .select(&["Kind", "Size"]);
        let [table, _] = month_tables(Month::of(day));
        let found = self.store.query(&table, &filter).await?;
        found
            .iter()
            .map(|entity| {
                let size = entity
                    .number("Size")
                    .and_then(|size| u64::try_from(size).ok());
                let size = size.ok_or_else(|| HotError::Unreadable("a line has no size".into()))?;
                Ok((entity.text("Kind").unwrap_or_default().to_string(), size))
            })
            .collect()
    }

    /// The sizes of the families over the days that exist. It reads one small entity for
    /// each line, so it costs about as many reads as the hot store holds lines.
    pub(super) async fn sizes(&self) -> Result<FamilySizes, HotError> {
        let mut sizes = FamilySizes::default();
        for row in self.all_day_rows().await?.into_values() {
            for (kind, bytes) in self.line_sizes(row.day, row.generation).await? {
                sizes.add_counted(family_name(&kind), bytes, 1);
            }
        }
        Ok(sizes)
    }
}
