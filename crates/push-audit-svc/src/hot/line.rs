//! A record line as the hot store keeps it: the columns to filter on, and the line itself.

use chrono::{DateTime, Utc};
use push_audit::record::Day;
use push_audit::{ChainedLine, decode_line};
use uuid::Uuid;

use super::HotError;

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
        })
    }
}

impl TryFrom<&ChainedLine> for HotLine {
    type Error = HotError;

    fn try_from(line: &ChainedLine) -> Result<HotLine, HotError> {
        HotLine::parse(&line.text)
    }
}
