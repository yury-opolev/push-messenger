//! The one-time backfill of messages stored before the trail (docs/audit-trail.md, "Backfill").
//!
//! With `backfill: true` and audit on, message-svc runs it once ever. It goes through the same
//! outbox as every record, so its records join the same chain at the time it ran: nothing is
//! back-dated. A record says when the message was sent as the chat database stores it, which
//! the trail did not witness. Only live messages are covered, in their current form, and only
//! of conversations stored as recorded before the backfill began: their members were told
//! already. The backfill never starts recording a conversation and never tells members.
//!
//! Each batch is one transaction on one conversation: its records, the marks of its messages
//! and the new cursor commit together. A batch yields to live traffic: it waits while its
//! share of the outbox cannot take it within its first half, and never makes a live record
//! refused.

use chrono::{DateTime, Utc};
use push_audit::Content;
use push_audit::record::backfill::{
    BackfillFinished, BackfillStarted, ConversationBackfilled, MessageBackfilled,
};
use push_audit::record::system::ConversationKind as RecordedKind;
use push_audit::record::{Actor, Payload, RecordKind, Timestamp};

use super::attachment_copy::Copying;
use super::records::{attachments, card_answer, content_type, text};
use super::{
    AuditMember, AuditSettings, BackfillCursor, BackfillProgress, BackfillState, Draft, Recording,
    actor_of, current, enqueue, members_list, offer, rule, take_due,
};
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::model::{ConversationKind, Entry};
use crate::service::Messaging;
use crate::store::{Store, Tx};

/// The least `buffer.maxRecords` that the backfill can work with. The outbox is split in 16
/// shares and a batch holds at most half of one: a conversation record and a message record
/// need a share of at least 4.
pub const BACKFILL_MIN_BOUND: i64 = 64;

/// What one call of [`Messaging::backfill_batch`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackfillStep {
    /// The backfill is off, or ran and ended, here or on another replica.
    Done,
    /// The sink is down or the outbox has no room for a batch now: try again later.
    Waiting,
    /// `buffer.maxRecords` is below [`BACKFILL_MIN_BOUND`]: no batch can ever fit. Nothing was
    /// stored. Raise the bound or turn `backfill` off.
    TooSmall,
    /// A batch committed after reading this many messages. Call again.
    Moved(usize),
}

/// Where a call stands before it reads any message.
enum Gate {
    Done,
    Open(BackfillState),
}

/// What a batch did inside its transaction.
enum Batch {
    Ended,
    /// The sink is down, the outbox has no room, or it refused a record meanwhile. The
    /// transaction rolls back.
    Yield,
    Moved {
        read: usize,
    },
}

/// What a conversation's records added.
#[derive(Default)]
struct Counts {
    conversations: u64,
    messages: u64,
}

/// Messages read per batch, at most. A batch queues them with one conversation record, which
/// has to fit in half of a share of `bound / 16`, so `bound / 32 - 2` messages leave slack.
fn room(limit: u32, bound: i64) -> u32 {
    let share = u32::try_from(bound / 32 - 2).unwrap_or(1);
    limit.min(share).max(1)
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
{
    /// Runs one batch of at most `limit` messages of the one-time backfill. It does nothing
    /// unless audit is on with `backfill: true`. The first call that finds no row begins the
    /// backfill and queues `backfill.started`; the call that finds no message left queues
    /// `backfill.finished` and ends it for good. Replicas may call at the same time: each
    /// batch locks the row.
    pub async fn backfill_batch(&self, limit: u32) -> DomainResult<BackfillStep> {
        let Some(settings) = self.audit.as_deref().filter(|set| set.config().backfill) else {
            return Ok(BackfillStep::Done);
        };
        if settings.config().buffer.max_records < BACKFILL_MIN_BOUND {
            return Ok(BackfillStep::TooSmall);
        }
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        let row = match gate(&mut tx, settings, now).await? {
            Gate::Open(row) => row,
            Gate::Done => return rolled_back(tx, BackfillStep::Done).await,
        };
        match batch(&mut tx, settings, &row, (limit, now)).await? {
            Batch::Yield => rolled_back(tx, BackfillStep::Waiting).await,
            Batch::Ended => {
                tx.commit().await?;
                Ok(BackfillStep::Done)
            }
            Batch::Moved { read } => {
                tx.commit().await?;
                Ok(BackfillStep::Moved(read))
            }
        }
    }
}

async fn rolled_back<T: Tx>(tx: T, step: BackfillStep) -> DomainResult<BackfillStep> {
    tx.rollback().await?;
    Ok(step)
}

/// Locks the backfill's row and, the first time, begins it.
async fn gate<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    now: DateTime<Utc>,
) -> DomainResult<Gate> {
    let known = tx.backfill_state().await?;
    if known.is_some_and(|row| row.finished_at.is_some()) {
        return Ok(Gate::Done);
    }
    let mut row = tx.lock_backfill().await?;
    if row.is_none() && tx.begin_backfill(now, settings.version()).await? {
        let payload = Payload::BackfillStarted(BackfillStarted {
            cutoff: Timestamp(now),
        });
        enqueue(
            tx,
            settings,
            &Draft::new(Actor::service(), now, payload).build(settings),
        )
        .await?;
    }
    if row.is_none() {
        row = tx.lock_backfill().await?;
    }
    Ok(match row {
        Some(row) if row.finished_at.is_none() => Gate::Open(row),
        _ => Gate::Done,
    })
}

/// Reads the next consented conversation's live messages, records them and moves the cursor
/// on. With no message left, ends the backfill. A conversation counts only if it was stored
/// as recorded when the backfill began, and still is under its lock.
async fn batch<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    row: &BackfillState,
    (limit, now): (u32, DateTime<Utc>),
) -> DomainResult<Batch> {
    let next = tx
        .next_backfill_conversation(row.cursor, row.started_at)
        .await?;
    let Some(conversation) = next else {
        finish(tx, settings, row, now).await?;
        return Ok(Batch::Ended);
    };
    tx.lock_audit_conversation(conversation).await?;
    // Read under the lock: a delete or an opt-out that waited for it has committed by now.
    let after = Some(row.cursor).filter(|at| at.conversation == conversation);
    let bound = settings.config().buffer.max_records;
    let entries = tx
        .backfill_messages(
            conversation,
            after.map_or(0, |at| at.seq),
            room(limit, bound),
        )
        .await?;
    let recorded = tx.audit_recording(conversation).await?;
    let Some(last) = entries
        .last()
        .filter(|_| recorded.is_some_and(|state| state.recorded))
    else {
        return skip(tx, conversation).await;
    };
    // Only after the conversation lock, as a live send takes them: conversation, then outbox.
    let needed = i64::try_from(entries.len() + 1).unwrap_or(i64::MAX);
    if !tx.audit_sink_has_room(bound, needed).await? {
        return Ok(Batch::Yield);
    }
    let members = tx.members(conversation).await?;
    let users: Vec<UserId> = current(&members).iter().map(|row| row.user_id).collect();
    let states = tx.audit_members(&users).await?;
    let recording = Recording {
        conversation,
        states,
        members: &members,
    };
    let first = after.is_none();
    let Some(counts) = record_all(tx, settings, &recording, (&entries, first, now)).await? else {
        return Ok(Batch::Yield);
    };
    let progress = BackfillProgress {
        cursor: BackfillCursor {
            conversation,
            seq: last.seq,
        },
        conversations: counts.conversations,
        messages: counts.messages,
    };
    tx.advance_backfill(progress).await?;
    Ok(Batch::Moved {
        read: entries.len(),
    })
}

/// Moves the cursor past a conversation with nothing to record, such as one that stopped being
/// recorded or lost its messages while the batch waited.
async fn skip<T: Tx>(tx: &mut T, conversation: ConversationId) -> DomainResult<Batch> {
    let progress = BackfillProgress {
        cursor: BackfillCursor::past(conversation),
        conversations: 0,
        messages: 0,
    };
    tx.advance_backfill(progress).await?;
    Ok(Batch::Moved { read: 0 })
}
/// Queues `backfill.finished` and ends the backfill.
async fn finish<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    row: &BackfillState,
    now: DateTime<Utc>,
) -> DomainResult<()> {
    let payload = Payload::BackfillFinished(BackfillFinished {
        cutoff: Timestamp(row.started_at),
        conversations: row.conversations,
        messages: row.messages,
    });
    let record = Draft::new(Actor::service(), now, payload).build(settings);
    enqueue(tx, settings, &record).await?;
    tx.finish_backfill(now).await
}

/// Queues the records of a recorded conversation's batch: the conversation itself in its
/// first batch, then each message that the trail does not have. `None` when the outbox
/// refused a record.
async fn record_all<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: &Recording<'_>,
    (entries, first, now): (&[Entry], bool, DateTime<Utc>),
) -> DomainResult<Option<Counts>> {
    let mut counts = Counts::default();
    if first {
        match record_conversation(tx, settings, recording, now).await? {
            Some(queued) => counts.conversations = u64::from(queued),
            None => return Ok(None),
        }
    }
    for entry in entries {
        if tx.audit_message(entry.message_id).await?.is_some() {
            continue;
        }
        match record_message(tx, settings, recording, (entry, now)).await? {
            Some(queued) => counts.messages += u64::from(queued),
            None => return Ok(None),
        }
    }
    Ok(Some(counts))
}

/// Queues `conversation.backfilled`, which lists the current members and so settles the
/// list that was due. `Some(false)` when `include` leaves it out, `None` when refused.
async fn record_conversation<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: &Recording<'_>,
    now: DateTime<Utc>,
) -> DomainResult<Option<bool>> {
    let conversation = recording.conversation;
    let Some(stored) = tx.get_conversation(conversation).await? else {
        return Ok(Some(false));
    };
    if !settings.includes(RecordKind::ConversationBackfilled) {
        return Ok(Some(false));
    }
    take_due(tx, conversation, now).await?;
    let kind = match stored.kind {
        ConversationKind::Direct => RecordedKind::Direct,
        ConversationKind::Group => RecordedKind::Group,
    };
    let payload = Payload::ConversationBackfilled(ConversationBackfilled {
        conversation_kind: kind,
        title: stored
            .title
            .filter(|_| settings.config().content == Content::Full),
        stored_created_at: Some(Timestamp(stored.created_at)),
    });
    let mut draft = Draft::new(Actor::service(), now, payload);
    draft.conversation = Some(conversation);
    draft.members_at_time = Some(members_list(tx, recording).await?);
    let queued = offer(tx, settings, &draft.build(settings)).await?;
    Ok(queued.then_some(true))
}

/// Marks the message as recorded, so that its later edits and deletes record the body they
/// replace, and queues `message.backfilled`. `Some(false)` when `include` leaves it out,
/// `None` when refused.
async fn record_message<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: &Recording<'_>,
    (entry, now): (&Entry, DateTime<Utc>),
) -> DomainResult<Option<bool>> {
    let content = settings.config().content;
    let captured = (content == Content::Full).then(|| entry.edit_seq.unwrap_or(entry.seq));
    tx.mark_audit_message(entry.conversation_id, entry.message_id, captured)
        .await?;
    if !settings.includes(RecordKind::MessageBackfilled) {
        return Ok(Some(false));
    }
    let copying = Copying {
        day: Timestamp(now).day(),
        at: now,
    };
    let payload = Payload::MessageBackfilled(MessageBackfilled {
        message_id: entry.message_id.0,
        content_type: content_type(entry.content_type),
        body: text(content, entry.body.as_deref()),
        answer: card_answer(entry),
        attachments: attachments(tx, settings, entry.message_id, Some(copying)).await?,
        stored_sent_at: Some(Timestamp(entry.server_ts)),
        edited: entry.edit_seq.is_some(),
    });
    let mut draft = Draft::new(sender(tx, &recording.states, entry).await?, now, payload);
    draft.conversation = Some(entry.conversation_id);
    let queued = offer(tx, settings, &draft.build(settings)).await?;
    Ok(queued.then_some(true))
}

/// The message's sender as the record's actor: its owner if it is an agent.
async fn sender<T: Tx>(tx: &mut T, members: &[AuditMember], entry: &Entry) -> DomainResult<Actor> {
    let user: UserId = entry.sender_id;
    let mut actor = match members.iter().any(|member| member.user == user) {
        true => rule::actor(members, user),
        false => actor_of(tx, user).await?,
    };
    actor.device_id = entry.sender_device_id.map(|device| device.0);
    Ok(actor)
}
