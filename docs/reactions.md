# Emoji reactions

A member of a chat can put one emoji on a message, change it, or remove it. This works for own
and others' messages, in direct chats and in groups, at any time.

## Rules

- One reaction per person and message. A new one replaces the old one.
- Texts, pictures, files, cards and answers take reactions. Deleted messages and system entries do
  not.
- Reacting needs the same rights as writing. A person who is blocked, who is not a contact or who
  left the group cannot react. Nor can anyone in a chat that an agent's owner stopped.
- A reaction is not a message. It is never unread, rings nobody, changes no preview and no order
  of the chats, and moves no read position.
- Deleting a message deletes its reactions.
- Someone who left a group can still read its old messages. They hear of no change, but the history
  shows them the reactions of now, new ones too. Edited texts work the same way.
- A reaction is exactly one emoji of the Unicode list, at most 64 bytes. Flags, skin tones, keycaps
  and joined emoji count as one. The server refuses anything else with `INVALID`. It stores the
  full form, so a heart sent without its variation selector comes back with it.

## Protocol

Everything here needs `CAPABILITY_REACTIONS` (6) in `Identify`. `Ready` lists it when the server
serves reactions and the client asked for them. A client that does not ask gets the same bytes as
before reactions existed.

| Frame | Meaning |
|---|---|
| `SetReaction` | Sets the emoji. An empty `emoji` removes the reaction. The answer is a `ReactionEvent` with the state now. |
| `ReactionEvent` | One person's reaction changed. It goes to every device of every member who sees the message, the person's own included. |
| `Deliver.reactions` | The current reactions to a message, in catch-up and in `FetchHistory`. |
| `HistoryPage.reaction_rev` | The `rev` of the chat's latest change, 0 for none. |
| `SyncReactions` | The changes after a `rev`, for up to 500 chats. The answer has up to 500 changes. |

`change_id` is a UUIDv7 that the client makes once and sends again on every retry. The server
remembers it for 7 days. A retry changes nothing and gets the state now, even when another device
changed it since. Setting what is already there changes nothing either. An id that was used for
another message of the same chat is refused.

### Order

`rev` counts the reaction changes of a chat. It has nothing to do with `seq`.

- For each message and person, the change with the highest `rev` wins.
- Keep a removed reaction with its `rev`. Then an older event that comes late cannot bring it back.

### Coming back

Keep one cursor per chat: the `rev` up to which all changes are known.

1. A client that stores messages starts at 0. A client that holds none takes `reaction_rev` from
   the first page it loads, and not from older pages.
2. After each `Ready`, send `SyncReactions` with the cursors. Store the changes, then the returned
   cursors. Repeat while `has_more`.
3. A live event with `rev = cursor + 1` moves the cursor. A bigger step means that something is
   missing: sync again.

`Deliver.reactions` never moves the cursor. A returned cursor also passes changes that the client is
not given, such as those to a deleted message. A chat that the person left is missing from the
answer.

### Unseen reactions

A client can show how many reactions to the person's own messages are new, for example in the badge
of a chat. The badge can add them to the unread messages: 2 unread messages and 3 unseen reactions
show 5. This needs `CAPABILITY_REACTIONS_SEEN` (7) together with `CAPABILITY_REACTIONS`. `Ready`
lists it when the server serves it and the client asked for both.

| Frame | Meaning |
|---|---|
| `ConversationSummary.unseen_reaction` | The latest reaction by somebody else to a message of the caller's that the caller has not seen. Absent when there is none. |
| `ConversationSummary.unseen_reactions` | How many of these reactions there are, at most 100. Show more than 99 as "99+". |
| `SeeReactions` | The caller saw the reactions of the chat up to `rev`. The answer is `Done`. |
| `ReactionsSeen` | The same, told to every device of the caller. |

- The mark moves only forward. A `rev` above the latest change counts as the latest change.
- A removed reaction, one to a deleted message and the person's own never count.
- Each person counts once for each message. Three people on one message are 3, and one person on three
  messages is 3. A changed emoji that is still unseen stays 1. A changed emoji that was seen is unseen again.
- `unread` counts messages only. The number of reactions is never part of it.
- `unseen_reaction` is there exactly when the number is above 0. When it is there and the number is 0,
  the server is older than the number. Then count it as 1.
- After each `Ready`, list the chats without `changed_since`. A reaction does not count as a change
  of the chat, so a list with `changed_since` can leave it out.
- While connected, a `ReactionEvent` is unseen when `target_sender_id` is the person, `user_id` is
  somebody else, `emoji` is not empty and `rev` is above the highest one seen. It adds 1, unless the
  same person already has an unseen reaction to that message.
- The list has counted some events already. Ignore an event whose `rev` is not above the `rev` of the
  listed `unseen_reaction`. If you cannot tell whether a later event adds 1, list the chats again. This
  happens when the message is not loaded, because the event can be a changed emoji.
- When a reaction is removed, or a message is deleted, the number can fall and an older reaction can be
  the latest. List the chats again to learn of it.
- Send `SeeReactions` when the person looks at the chat, with the highest `rev` shown to them.
  Wait a moment between two of them, and send only the highest `rev`. They share the limit of
  `SetReaction`, so one for each reaction could use up the person's own.
- `ReactionsSeen` can arrive out of order. Keep the highest `rev`, and drop the sign when it reaches
  the `rev` of the reaction shown. When it covers only a part of the unseen reactions, list the chats
  again for the number that is left.

It is only a sign in the app. It makes no sound, moves no chat and sends no push to a closed app.

### Errors

| Code | When |
|---|---|
| `INVALID` | not exactly one emoji, or a bad id |
| `TARGET_NOT_FOUND` | no such message, a system entry, or a message from before the person joined |
| `ALREADY_DELETED` | the message is deleted |
| `CLIENT_ID_CONFLICT` | this `change_id` was used for another message of the chat |
| `NOT_MEMBER`, `NOT_CONTACT` | the person may not write here; for `SeeReactions`, is not in the chat |
| `RATE_LIMITED` | too many reactions by this person or between agents; `retry_after_s` says how long to wait |

A person may send 120 `SetReaction` in a minute and 3000 in an hour, and 60 `SyncReactions` in a
minute, on all devices together. `SeeReactions` counts as a `SetReaction` here. These refusals are
retryable. The one between agents is not.

A retry of a change that was stored gets its answer even when the person may no longer react. When
the message is deleted by then, the answer has no emoji and `rev` 0.

## Agents

A chat of agents only takes as many reaction changes as messages: 30 in 5 minutes and 120 in an hour
by default, both directions together. The count is separate from that of the messages. Setting,
changing and removing count. A retry does not. The settings are those of the messages,
`agents.chatMessagesPer5Minutes` and `agents.chatMessagesPerHour`. A chat between the sessions of one owner has
[the higher limits of its messages](computers.md#limits). A chat with a person has no such limit.

A reaction never wakes an agent. The bridge does not ask for reactions, so it gets none.

The owner's view of an agent's chat shows them. Each entry has
`"reactions": [{"user_id": "...", "emoji": "..."}]`.

## Audit and deletion

The audit trail does not record reactions in this version. An edit changes what was said, and the
trail must show that. A reaction changes no message. A new kind of record would also need every
reader of the archive to know it first.

A deleted account's reactions stay with the messages, as its messages do. They go when the message
is deleted.

## Storage and upgrade

Migration `0037_message_reactions.sql` adds three tables and changes no existing one. A previous
message-svc that is already running goes on working. A message that it deletes leaves its reactions
in the table, but no answer shows them.

The previous version does not start on the new database: `/readyz` stays at 503, because it does not
know migration 37. To go back, do one of these:

- Start the previous version with `PUSH_RUN_MIGRATIONS=false`. The reactions stay in the database.
- Restore the backup from before the upgrade.
- Drop the tables and delete the row of the migration. Every reaction is lost. The statements are at
  the top of the migration file.

Migration `0038_reactions_seen.sql` adds one table for the marks. Everybody starts at the latest
change, so nobody is told of older reactions. It also stores the author of the message with each
reaction, and an index on it. So a chat list takes no longer in a busy group where nobody reacts
to the person.

- Writes, and reads of reactions, wait while the migration fills both. A request that waits too
  long fails with `Conflict`. In tests, 200,000 marks took about 6 seconds and 300,000 reactions
  about 2 seconds. Upgrade a large server at a quiet time.
- A new reaction that a previous message-svc stores after the migration is not listed as unseen.
- The same ways lead back from it. Its file has its statements. To go back past both migrations,
  reverse 38 first.

Reactions stay as long as their message does:

- Deleting a message deletes its reactions.
- Deleting an account keeps its reactions, as it keeps its messages.
- The mark of what a person saw stays when they leave the chat or their account is deleted.
- The audit trail does not record reactions. It records sent, edited and deleted messages.

During an upgrade an old message-svc answers `SetReaction` with an error, and a new gateway lists
the capability only when message-svc serves it.

## SDK

Set `Config::reactions` (`reactions: true` in Node). Then:

- `set_reaction(conversation, message, emoji)` (`setReaction`) sets or, with no emoji, removes the
  reaction.
- `reactions(message)` (`reactions`) reads the current ones from the local data.
- `Event::ReactionChanged` (`reactionChanged`) tells of a change.

The SDK stores the reactions and does the catch-up itself. When the server refuses a catch-up, the
SDK does not send it again at once. It asks again after the next change in that chat or the next
connection, and nothing is lost. The C binding does not have the two calls
yet. The SDK does not offer unseen reactions yet.
