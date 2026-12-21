//! Which records a query selects, the same way in the hot store and in the archive.
//!
//! [`Matcher`] sees records in day, shard and sequence order, and decides each one. The hot
//! store pre-filters in SQL and hands its candidates to the matcher; the archive scan hands it
//! every record of the days. So both give the same lines by construction.
//!
//! A person is a member of a conversation from the latest member list at or before a
//! record. Only records of the queried days count: a conversation whose list lies before the
//! range has no known members.

use std::collections::HashMap;

use push_audit::ChainedRecord;
use push_audit::record::{ActorKind, Day};
use uuid::Uuid;

use super::{HotError, HotReader};

/// What an actor is to the records selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActorRole {
    /// The records the actor made.
    Author,
    /// The records of conversations the actor was a member of.
    Member,
    Both,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub from: Day,
    pub to: Day,
    pub conversation: Option<Uuid>,
    pub actor: Option<(Uuid, ActorRole)>,
}

/// Decides records of a query, in chain order.
#[derive(Clone)]
pub struct Matcher {
    query: Query,
    /// Whether the actor is in the latest member list seen of each conversation.
    member_of: HashMap<Uuid, bool>,
}

impl Matcher {
    pub fn new(query: &Query) -> Matcher {
        Matcher {
            query: query.clone(),
            member_of: HashMap::new(),
        }
    }

    /// Whether the record is selected. Call it for every record of the days, in order.
    pub fn accept(&mut self, chained: &ChainedRecord) -> bool {
        let record = &chained.record;
        if let (Some(conversation), Some(members), Some((actor, _))) = (
            record.conversation_id,
            &record.members_at_time,
            &self.query.actor,
        ) {
            let listed = members.iter().any(|member| member.id == *actor);
            self.member_of.insert(conversation, listed);
        }
        if chained.day < self.query.from || chained.day > self.query.to {
            return false;
        }
        if self
            .query
            .conversation
            .is_some_and(|wanted| record.conversation_id != Some(wanted))
        {
            return false;
        }
        let Some((actor, role)) = self.query.actor else {
            return true;
        };
        let author = record.actor.id == actor && record.actor.kind != ActorKind::Service;
        let member = record
            .conversation_id
            .and_then(|conversation| self.member_of.get(&conversation))
            .copied()
            .unwrap_or(false);
        match role {
            ActorRole::Author => author,
            ActorRole::Member => member,
            ActorRole::Both => author || member,
        }
    }
}

/// The lines of the hot store that `query` selects.
pub async fn hot_lines(reader: &dyn HotReader, query: &Query) -> Result<Vec<String>, HotError> {
    let mut matcher = Matcher::new(query);
    let mut lines = Vec::new();
    for candidate in reader.candidates(query).await? {
        let chained = push_audit::decode_line(&candidate.text)
            .map_err(|error| HotError::Unreadable(error.to_string()))?;
        if matcher.accept(&chained) {
            lines.push(candidate.text);
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests;
