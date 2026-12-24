//! Reactions in the local store: the latest state of each person's reaction to a message, and
//! per conversation how far the server's changes are known. A removed reaction stays with its
//! rev, so an older change that comes late cannot bring it back.

use push_domain::{ConversationId, MessageId, UserId};
use push_proto::v1::{Deliver, ReactionCursor};
use rusqlite::{OptionalExtension, params};

use super::{Store, bytes, id_of, uuid_at};
use crate::SdkError;
use crate::reactions::{Reaction, Revised};

pub(super) const SCHEMA_V9: &str = "
CREATE TABLE reaction (
    message_id      BLOB NOT NULL,
    user_id         BLOB NOT NULL,
    conversation_id BLOB NOT NULL,
    -- Null: removed.
    emoji           TEXT,
    rev             INTEGER NOT NULL,
    PRIMARY KEY (message_id, user_id)
);
CREATE INDEX reaction_by_rev ON reaction (conversation_id, rev);
CREATE TABLE reaction_cursor (
    conversation_id BLOB PRIMARY KEY,
    rev             INTEGER NOT NULL
);
-- A deleted message, or another user's data, takes its reactions with it.
CREATE TRIGGER reaction_message_deleted AFTER UPDATE OF deleted ON message WHEN NEW.deleted = 1
BEGIN
    DELETE FROM reaction WHERE message_id = NEW.message_id;
END;
CREATE TRIGGER reaction_conversation_gone AFTER DELETE ON conversation
BEGIN
    DELETE FROM reaction WHERE conversation_id = OLD.id;
    DELETE FROM reaction_cursor WHERE conversation_id = OLD.id;
END;
";

impl Store {
    /// Keeps a reaction unless a change at least as new is held. Whether it changed what the
    /// app sees.
    pub fn put_reaction(&mut self, new: &Revised) -> Result<bool, SdkError> {
        let Revised { reaction, rev } = new;
        let key = params![bytes(reaction.message_id.0), bytes(reaction.user_id.0)];
        let held: Option<(Option<String>, i64)> = self
            .conn
            .query_row(
                "SELECT emoji, rev FROM reaction WHERE message_id = ?1 AND user_id = ?2",
                key,
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (shown, known) = held.unwrap_or((None, 0));
        if known >= *rev {
            return Ok(false);
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO reaction (message_id, user_id, conversation_id, emoji, rev)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                bytes(reaction.message_id.0),
                bytes(reaction.user_id.0),
                bytes(reaction.conversation_id.0),
                reaction.emoji,
                rev,
            ],
        )?;
        Ok(shown != reaction.emoji)
    }

    /// Keeps the reactions a delivered entry carries; those that changed what the app sees.
    pub fn take_reactions(&mut self, entry: &Deliver) -> Result<Vec<Reaction>, SdkError> {
        let mut changed = Vec::new();
        for reaction in &entry.reactions {
            let new = Revised {
                reaction: Reaction {
                    conversation_id: ConversationId(id_of(&entry.conversation_id)?),
                    message_id: MessageId(id_of(&entry.message_id)?),
                    user_id: UserId(id_of(&reaction.user_id)?),
                    emoji: Some(reaction.emoji.clone()),
                },
                rev: reaction.rev,
            };
            if self.put_reaction(&new)? {
                changed.push(new.reaction);
            }
        }
        Ok(changed)
    }

    /// The current reactions to a message, the oldest first.
    pub fn reactions(&self, message: MessageId) -> Result<Vec<Reaction>, SdkError> {
        let mut statement = self.conn.prepare_cached(
            "SELECT conversation_id, user_id, emoji FROM reaction
             WHERE message_id = ?1 AND emoji IS NOT NULL ORDER BY rev",
        )?;
        let rows = statement.query_map(params![bytes(message.0)], |row| {
            Ok(Reaction {
                conversation_id: ConversationId(uuid_at(row, 0)?),
                message_id: message,
                user_id: UserId(uuid_at(row, 1)?),
                emoji: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// How far the changes of each stored conversation are known.
    pub fn reaction_cursors(&self) -> Result<Vec<ReactionCursor>, SdkError> {
        let mut statement = self.conn.prepare(
            "SELECT c.id, COALESCE(r.rev, 0) FROM conversation c
             LEFT JOIN reaction_cursor r ON r.conversation_id = c.id ORDER BY c.id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(ReactionCursor {
                conversation_id: row.get(0)?,
                rev: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The changes of the conversation are known up to `cursor`. The cursor to ask again from,
    /// when a later change is held already: those in between are missing.
    pub fn reach_reactions(
        &mut self,
        cursor: &ReactionCursor,
    ) -> Result<Option<ReactionCursor>, SdkError> {
        let id = &cursor.conversation_id;
        self.conn.execute(
            "INSERT INTO reaction_cursor (conversation_id, rev) VALUES (?1, ?2)
             ON CONFLICT (conversation_id) DO UPDATE SET rev = MAX(rev, excluded.rev)",
            params![id, cursor.rev],
        )?;
        let (rev, latest): (i64, i64) = self.conn.query_row(
            "SELECT rev, (SELECT COALESCE(MAX(rev), 0) FROM reaction WHERE conversation_id = ?1)
             FROM reaction_cursor WHERE conversation_id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((latest > rev).then(|| ReactionCursor {
            conversation_id: id.clone(),
            rev,
        }))
    }

    /// A live change `rev` arrived: moves the cursor when nothing is missing before it. The
    /// cursor to ask from otherwise.
    pub fn follow_reaction(
        &mut self,
        conversation: ConversationId,
        rev: i64,
    ) -> Result<Option<ReactionCursor>, SdkError> {
        let known: i64 = self
            .conn
            .query_row(
                "SELECT rev FROM reaction_cursor WHERE conversation_id = ?1",
                params![bytes(conversation.0)],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let next = if rev == known + 1 { rev } else { known };
        self.reach_reactions(&ReactionCursor {
            conversation_id: bytes(conversation.0),
            rev: next,
        })
    }
}

#[cfg(test)]
mod tests {
    use push_proto::v1::{self, EntryKind};

    use super::*;
    use crate::store::tests::{entry, fixture};

    #[test]
    fn a_delete_and_another_owner_take_the_reactions_along() {
        let mut f = fixture();
        let mut message = entry(f.conversation, f.peer, 1, EntryKind::Message);
        message.reactions = vec![v1::Reaction {
            user_id: bytes(f.peer.0),
            emoji: "\u{1f44d}".to_owned(),
            rev: 1,
        }];
        let id = MessageId(id_of(&message.message_id).unwrap());
        f.store.apply_deliver(&message).unwrap();
        assert_eq!(f.store.take_reactions(&message).unwrap().len(), 1);
        assert_eq!(f.store.take_reactions(&message).unwrap(), []);
        assert_eq!(f.store.reactions(id).unwrap().len(), 1);

        let mut delete = entry(f.conversation, f.peer, 2, EntryKind::Delete);
        (delete.target_seq, delete.body) = (Some(1), None);
        f.store.apply_deliver(&delete).unwrap();
        assert_eq!(f.store.reactions(id).unwrap(), []);

        f.store.take_reactions(&message).unwrap();
        f.store.bind_owner(UserId::new()).unwrap();
        assert_eq!(f.store.reactions(id).unwrap(), []);
        assert_eq!(f.store.reaction_cursors().unwrap(), []);
    }
}
