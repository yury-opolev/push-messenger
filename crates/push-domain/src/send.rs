use chrono::{DateTime, Utc};

use crate::audit::{self, Moment, ViewChange};
use crate::clock::Clock;
use crate::conversations::require_conversation;
use crate::correlation::SendCorrelation;
use crate::error::{DomainError, DomainResult};
use crate::hiding::peer_deleted;
use crate::ids::{AttachmentId, ClientMsgId, ConversationId, DeviceId, MessageId, UserId};
use crate::model::{
    ContentType, Conversation, ConversationKind, Entry, EntryKind, GroupPositions, Member,
    SendReceipt,
};
use crate::notify::{Event, NewMessage, Notifier};
use crate::read::{direct_receipt, group_positions_before, group_receipt};
use crate::rich::{Content, check_answer, check_rich};
use crate::send_attachments::Claim;
use crate::service::{Messaging, current_member_ids, require_device};
use crate::sessions::stated_approvals;
use crate::stops::may_talk;
use crate::store::{InsertOutcome, Store, Tx};
use crate::validation::validate_text;

/// A message to append. `sender` and `device` come from the verified token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendMessage {
    pub sender: UserId,
    pub device: DeviceId,
    pub conversation: ConversationId,
    /// Chosen by the client before the first attempt and reused on every retry.
    pub client_msg_id: ClientMsgId,
    /// `Text`, `Rich` or `Answer`; a system event cannot be sent.
    pub content_type: ContentType,
    pub body: Vec<u8>,
    pub client_ts: Option<DateTime<Utc>>,
    /// Uploads of the sender for the message to claim, in display order: at most
    /// [`MAX_ATTACHMENTS_PER_MESSAGE`](crate::MAX_ATTACHMENTS_PER_MESSAGE) images plus the service's file limit, distinct, and only on a `Text` message, whose body
    /// (the caption) may then be empty.
    pub attachments: Vec<AttachmentId>,
    /// Whether the sender's connection takes files. Without it, claiming a file is
    /// `NotAvailable`.
    pub files_allowed: bool,
    /// The agent turn behind the message, for the audit trail only.
    pub correlation: Option<SendCorrelation>,
    /// Whether the sender works without its owner's approval now. It counts only from the agent
    /// of a session, for a text to another agent of the same owner.
    pub approvals_off: Option<bool>,
}

/// A text message to append. `sender` and `device` come from the verified token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendText {
    pub sender: UserId,
    pub device: DeviceId,
    pub conversation: ConversationId,
    /// Chosen by the client before the first attempt and reused on every retry.
    pub client_msg_id: ClientMsgId,
    pub body: Vec<u8>,
    pub client_ts: Option<DateTime<Utc>>,
}

/// After the content passed its checks: the card that an `Answer` answers, and whether the message
/// is itself a card that waits for an answer.
async fn checked_card<T: Tx>(
    tx: &mut T,
    content: &Content,
    sender: UserId,
    member: &Member,
) -> DomainResult<(Option<Entry>, bool)> {
    Ok(match content {
        Content::Text => (None, false),
        Content::Rich(body) => (None, check_rich(tx, sender, body).await?),
        Content::Answer(body) => (Some(check_answer(tx, member, body).await?), false),
    })
}

/// The answer at `seq` closes the card that it answers, if it answers one.
async fn close_card<T: Tx>(tx: &mut T, card: Option<Entry>, seq: i64) -> DomainResult<()> {
    let Some(mut card) = card else {
        return Ok(());
    };
    card.answer_seq = Some(seq);
    tx.update_entry(card).await
}

/// The entry of `command`, which is `card`'s answer when there is one. It takes the body.
fn entry_of(
    command: &mut SendMessage,
    (conversation_id, seq, server_ts): (ConversationId, i64, DateTime<Utc>),
    card: Option<&Entry>,
) -> Entry {
    Entry {
        conversation_id,
        seq,
        message_id: MessageId::new(),
        client_msg_id: command.client_msg_id,
        kind: EntryKind::Message,
        target_seq: card.map(|card| card.seq),
        sender_id: command.sender,
        sender_device_id: Some(command.device),
        content_type: command.content_type,
        body: Some(std::mem::take(&mut command.body)),
        client_ts: command.client_ts,
        server_ts,
        edited_at: None,
        edit_seq: None,
        deleted_at: None,
        answer_seq: None,
        approvals_off: None,
    }
}

/// An open transaction holding the conversation lock, allowed to append one entry at `seq`.
pub(crate) struct Append<T> {
    pub(crate) tx: T,
    pub(crate) conversation: Conversation,
    /// Every member row, current and former.
    pub(crate) members: Vec<Member>,
    /// The sender's member row.
    pub(crate) member: Member,
    pub(crate) seq: i64,
    pub(crate) now: DateTime<Utc>,
    /// A group's group-wide positions before this entry; `None` for a direct conversation.
    pub(crate) group_before: Option<GroupPositions>,
}

pub(crate) enum Prepared<T> {
    /// The `client_msg_id` is already stored: this is its original receipt.
    Retry(SendReceipt),
    Ready(Box<Append<T>>),
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Appends a text message. A retry with the same `client_msg_id` returns the original
    /// receipt, stores nothing new and publishes nothing — even if the sender has since lost
    /// the right to send.
    ///
    /// Advances the sender's read position to what the sending device has already received
    /// (its delivery position): replying marks as read everything the user could have seen,
    /// never messages their device has not received yet. When it moves, the sender's
    /// devices learn the new position, and if it passes over a message from the other
    /// member of a direct conversation, they get a read receipt. A group's members get its
    /// group-wide positions if they moved.
    pub async fn send_text(&self, command: SendText) -> DomainResult<SendReceipt> {
        self.send_message(SendMessage {
            sender: command.sender,
            device: command.device,
            conversation: command.conversation,
            client_msg_id: command.client_msg_id,
            content_type: ContentType::Text,
            body: command.body,
            client_ts: command.client_ts,
            attachments: Vec::new(),
            files_allowed: false,
            correlation: None,
            approvals_off: None,
        })
        .await
    }

    /// Appends a message of any content type a client may send, as [`Self::send_text`]
    /// does a text (spec 2026-10-26, "Enforcement").
    ///
    /// A `Rich` body must fill an approved template that the sender's kind may use, with
    /// valid params. An `Answer` body must answer a card of the conversation that the
    /// sender may see, sent by someone else, not deleted and not answered yet, whose
    /// template is still approved, with values the card offers; the answer's entry
    /// targets the card (`target_seq`), and the card records the answer's seq as its
    /// `answer_seq`, so a second answer is `CardAnswered`. The body is checked before the
    /// transaction; the registry and the card are checked after a retry has been
    /// answered, so a retry gets its original receipt even if the template was revoked
    /// since.
    ///
    /// A message with attachments (spec 2026-12-09 image attachments §1) is a `Text` whose
    /// body, the caption, may be empty. Attachments on a server that does not accept them
    /// are `NotAvailable`. The uploads are claimed in the append's transaction, after a
    /// retry has been answered, so a retry never claims again; a claim that fails (unknown,
    /// another user's, already used or expired) is `Invalid` naming the problem.
    pub async fn send_message(&self, mut command: SendMessage) -> DomainResult<SendReceipt> {
        let content = if command.attachments.is_empty() {
            Content::parse(command.content_type, &command.body)?
        } else {
            self.check_attachments(&command)?;
            if !command.body.is_empty() {
                validate_text(&command.body)?;
            }
            Content::Text
        };
        let prepared = self
            .prepare_append(
                command.sender,
                command.device,
                command.conversation,
                command.client_msg_id,
                EntryKind::Message,
                Some(command.content_type),
            )
            .await?;
        let Append {
            mut tx,
            conversation,
            members,
            member,
            seq,
            now,
            group_before,
        } = match prepared {
            Prepared::Retry(receipt) => return Ok(receipt),
            Prepared::Ready(append) => *append,
        };
        // After the retry: a retry gets its receipt even once attachments are switched off.
        if !command.attachments.is_empty() && !self.attachments_enabled {
            return Err(DomainError::NotAvailable(
                "attachments are not available on this server",
            ));
        }
        let (card, asks) = checked_card(&mut tx, &content, command.sender, &member).await?;

        let entry = Entry {
            approvals_off: stated_approvals(&mut tx, &command, &members).await?,
            ..entry_of(&mut command, (conversation.id, seq, now), card.as_ref())
        };
        let receipt = SendReceipt::from(&entry);

        if tx.insert_entry(entry).await? == InsertOutcome::Duplicate {
            // Backstop: the lookup in `prepare_append` normally catches retries. Rolling back
            // returns `seq` to the counter, keeping the log gapless.
            tx.rollback().await?;
            return self
                .replay_append(
                    conversation.id,
                    command.client_msg_id,
                    command.sender,
                    EntryKind::Message,
                    Some(command.content_type),
                )
                .await;
        }
        if !command.attachments.is_empty() {
            let claim = Claim::new(&command, conversation.id, receipt.message_id, now);
            self.claim_checked(&mut tx, claim).await?;
        }
        close_card(&mut tx, card, seq).await?;
        let device_position = tx
            .get_cursor(command.device, conversation.id)
            .await?
            .unwrap_or(0);
        let read_moved = tx
            .raise_read_seq(conversation.id, command.sender, device_position)
            .await?;
        let read_receipt = direct_receipt(
            &mut tx,
            &conversation,
            command.sender,
            member.read_seq.max(member.visible_from_seq - 1),
            device_position,
        )
        .await?;
        let group = group_receipt(&mut tx, &conversation, seq, group_before).await?;
        let mut shown = show_again(&mut tx, &conversation, self.moment_at(now)).await?;
        let (audit, correlation) = (self.audit.as_deref(), command.correlation.take());
        shown.extend(audit::sent(&mut tx, audit, &members, &receipt, correlation).await?);
        tx.commit().await?;

        let users = current_member_ids(&members);
        self.tell_stored(&command, asks, now, &users);
        let mut events = vec![Event::EntriesAvailable { users }];
        events.extend(shown);
        if read_moved {
            events.push(Event::ReadPositionChanged {
                user: command.sender,
                conversation: conversation.id,
                read_seq: device_position,
            });
        }
        events.extend(read_receipt);
        events.extend(group);
        self.publish(events).await;
        Ok(receipt)
    }

    /// Tells the notifier of the message of `command`, stored at `now` in a conversation of
    /// `members`.
    fn tell_stored(
        &self,
        command: &SendMessage,
        asks: bool,
        now: DateTime<Utc>,
        members: &[UserId],
    ) {
        let others = members.iter().filter(|member| **member != command.sender);
        self.notifier.message_stored(NewMessage {
            conversation: command.conversation,
            sender: command.sender,
            recipients: others.copied().collect(),
            content_type: command.content_type,
            asks,
            sent_at: now,
        });
    }

    /// The common start of every append (spec §4.2): checks the device, locks the
    /// conversation and takes the next `seq`, answers a retry with its original receipt,
    /// then checks that the sender may write and that a chat between agents still takes a
    /// message ([`AgentChatLimits`](crate::AgentChatLimits)). `content_type` is the content type a send
    /// appends, which its retry must match; `None` for an edit or delete.
    pub(crate) async fn prepare_append(
        &self,
        sender: UserId,
        device: DeviceId,
        conversation: ConversationId,
        client_msg_id: ClientMsgId,
        kind: EntryKind,
        content_type: Option<ContentType>,
    ) -> DomainResult<Prepared<S::Tx>> {
        let mut tx = self.store.begin().await?;
        if require_device(&mut tx, device).await? != sender {
            return Err(DomainError::UnknownDevice);
        }
        let conversation = require_conversation(&mut tx, conversation).await?;
        let now = self.clock.now();
        let seq = tx.next_seq(conversation.id, now).await?;

        // A non-member reusing an existing `client_msg_id` gets `ClientIdConflict`; that is
        // acceptable because ids are random and chosen by the client.
        // A retry of an entry that is already stored always gets its original receipt,
        // even if the sender has since lost the right to send. Checked under the
        // conversation lock taken by `next_seq`, so it cannot race a concurrent attempt.
        if let Some(original) = tx
            .entry_by_client_id(conversation.id, client_msg_id)
            .await?
        {
            tx.rollback().await?;
            return receipt_for(&original, sender, kind, content_type).map(Prepared::Retry);
        }

        tx.lock_users(&[sender]).await?;
        if tx.is_user_deleted(sender).await? {
            return Err(DomainError::NotAllowed);
        }
        let members = tx.members(conversation.id).await?;
        let member = members
            .iter()
            .find(|member| member.user_id == sender && member.is_current())
            .cloned()
            .ok_or(DomainError::NotMember)?;
        require_contacts(&mut tx, &conversation, &members, sender).await?;
        if kind == EntryKind::Message {
            self.chat_limits
                .check(&mut tx, &members, &member, now)
                .await?;
        }
        let group_before = group_positions_before(&mut tx, &conversation, seq - 1).await?;
        Ok(Prepared::Ready(Box::new(Append {
            tx,
            conversation,
            members,
            member,
            seq,
            now,
            group_before,
        })))
    }

    /// The receipt of an already stored entry, if it is the same sender's entry of the
    /// same kind (and, for a send, content type).
    pub(crate) async fn replay_append(
        &self,
        conversation: ConversationId,
        client_msg_id: ClientMsgId,
        sender: UserId,
        kind: EntryKind,
        content_type: Option<ContentType>,
    ) -> DomainResult<SendReceipt> {
        let mut tx = self.store.begin().await?;
        let original = tx
            .entry_by_client_id(conversation, client_msg_id)
            .await?
            .ok_or_else(|| {
                DomainError::Store("duplicate entry disappeared after a conflict".into())
            })?;
        tx.rollback().await?;
        receipt_for(&original, sender, kind, content_type)
    }
}

/// In a direct conversation, the sender and the other member may talk to each other
/// (`NotContact`); a group asks nothing.
pub(crate) async fn require_contacts<T: Tx>(
    tx: &mut T,
    conversation: &Conversation,
    members: &[Member],
    sender: UserId,
) -> DomainResult<()> {
    if conversation.kind != ConversationKind::Direct {
        return Ok(());
    }
    for peer in members.iter().filter(|member| member.user_id != sender) {
        if !may_talk(tx, sender, peer.user_id).await? {
            return Err(DomainError::NotContact);
        }
    }
    Ok(())
}

/// A new message shows a hidden direct conversation again to everyone who hid it. Returns
/// the flags each of them gets.
async fn show_again<T: Tx>(
    tx: &mut T,
    conversation: &Conversation,
    at: Moment<'_>,
) -> DomainResult<Vec<Event>> {
    let mut shown = Vec::new();
    if conversation.kind != ConversationKind::Direct {
        return Ok(shown);
    }
    for user in tx.unhide_conversation(conversation.id, at.now).await? {
        let change = ViewChange::automatic(user, conversation.id, false).under_lock();
        let told = audit::hidden(tx, at, change).await?;
        let peer_deleted = peer_deleted(tx, user, conversation.id).await?;
        shown.push(Event::ConversationFlags {
            user,
            conversation: conversation.id,
            hidden: false,
            peer_deleted,
        });
        shown.extend(told);
    }
    Ok(shown)
}

/// The receipt of a stored entry, if `sender` stored it as an entry of `kind` and, when
/// given, of `content_type`. An edit or delete takes its target's content type, so only a
/// send compares it.
fn receipt_for(
    original: &Entry,
    sender: UserId,
    kind: EntryKind,
    content_type: Option<ContentType>,
) -> DomainResult<SendReceipt> {
    if original.sender_id != sender
        || original.kind != kind
        || content_type.is_some_and(|content_type| original.content_type != content_type)
    {
        return Err(DomainError::ClientIdConflict);
    }
    Ok(SendReceipt::from(original))
}
