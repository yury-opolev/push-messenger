//! A record line as the hot store keeps it: the columns to filter on, and the line itself.

use chrono::{DateTime, Utc};
use push_audit::record::Day;
use push_audit::{ChainedLine, decode_line};
use uuid::Uuid;

use super::HotError;

/// Where a line sits in the archive: its object and its place in the object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub object: String,
    pub index: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotLine {
    pub day: Day,
    pub shard: u32,
    pub seq: u64,
    pub record_id: Uuid,
    pub conversation_id: Option<Uuid>,
    pub actor_id: Uuid,
    pub kind: String,
    pub occurred_at: DateTime<Utc>,
    /// The members of a snapshot record.
    pub members: Option<Vec<Uuid>>,
    /// The chained JSONL line, byte for byte as the archive holds it.
    pub text: String,
    /// The archive object the line was read from, when a store that cannot hold it may point
    /// there instead. A line that comes from the feed has none.
    pub origin: Option<Origin>,
}

impl HotLine {
    /// Reads a chained record line.
    pub fn parse(text: &str) -> Result<HotLine, HotError> {
        let chained = decode_line(text).map_err(|error| HotError::Unreadable(error.to_string()))?;
        let record = chained.record;
        Ok(HotLine {
            day: chained.day,
            shard: chained.shard,
            seq: chained.seq,
            record_id: record.id,
            conversation_id: record.conversation_id,
            actor_id: record.actor.id,
            kind: record.body.kind().as_str().to_string(),
            occurred_at: record.occurred_at.0,
            members: record
                .members_at_time
                .map(|members| members.into_iter().map(|member| member.id).collect()),
            text: text.to_string(),
            origin: None,
        })
    }

    /// The line, marked as line `index` of the archive object `object`.
    pub fn within(self, object: &str, index: u32) -> HotLine {
        let origin = Origin {
            object: object.to_string(),
            index,
        };
        HotLine {
            origin: Some(origin),
            ..self
        }
    }
}

impl TryFrom<&ChainedLine> for HotLine {
    type Error = HotError;

    fn try_from(line: &ChainedLine) -> Result<HotLine, HotError> {
        HotLine::parse(&line.text)
    }
}
