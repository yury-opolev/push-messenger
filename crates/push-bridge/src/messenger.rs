//! The core's way to push-messenger: a small [`Messenger`] trait, the [`SdkMessenger`]
//! over a signed-in `push_sdk::Client`, and the [`TestMessenger`] tests drive the core with.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use push_sdk::{
    ActivityState, AgentSettings, AttachmentId, AttachmentInfo, AuditDisclosure, AuditSelf, Client,
    ClientMsgId, ContactState, ConversationId, ConversationKind, Event, Events, ImageUpload,
    InboundPolicy, Message, MessageId, MessageKind, MessageStatus, OtherSession, OutboxKind,
    OutgoingAction, OutgoingFile, OutgoingPolicy, ScanState, SdkError, UserId,
};
use serde_json::json;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::trail::{Trail, TrailLink};

pub use crate::rich_body::{param, template};
pub use call::Call;
use fixtures::{check_rich, now_us};
pub use history::Range;
pub use outgoing::{Outgoing, Place};
pub use peer::Peer;

mod audit;
mod call;
mod fixtures;
mod history;
mod kinds;
mod outgoing;
mod peer;
mod reads;
mod script;
mod trail_link;

/// Events waiting for the core, as the SDK's own queue.
pub const EVENT_QUEUE: usize = 10_000;

/// What the core needs from push-messenger.
#[async_trait::async_trait]
pub trait Messenger: TrailLink + Send + Sync + 'static {
    /// The agent's own user id.
    fn me(&self) -> UserId;
    /// The agent's owner, from its own profile (`owner_user_id`).
    async fn owner(&self) -> Result<UserId, SdkError>;
    /// The direct conversation with `peer`, opened (OpenDirect) when new: the bridge
    /// asks it for the owner only (never gated); see [`Messenger::open_direct`].
    async fn direct(&self, peer: UserId) -> Result<ConversationId, SdkError>;
    /// Queues a RICH body; the server may still refuse it (`Event::SendFailed`).
    fn send_rich(&self, conversation: ConversationId, body: &str) -> Result<ClientMsgId, SdkError>;
    /// Replaces the RICH body of the agent's message `id`. The id of the edit: the server may
    /// still refuse it (`Event::SendFailed`).
    fn edit_rich(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        body: &str,
    ) -> Result<ClientMsgId, SdkError>;
    /// What this account puts into its chats. Each send tells it.
    fn outgoing(&self) -> &Outgoing;
    /// [`Messenger::edit_rich`] while `id` is the newest message of `conversation`. `None`: it is
    /// not, and nothing changes.
    fn edit_newest(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        body: &str,
    ) -> Option<Result<ClientMsgId, SdkError>> {
        let edit = || self.edit_rich(conversation, id, body);
        self.outgoing().edit_newest(conversation, id, edit)
    }
    fn send_text(&self, conversation: ConversationId, text: &str) -> Result<ClientMsgId, SdkError>;
    /// The agent of a session works without its owner's approval from now on, or with it again.
    /// Each later message to another agent of the owner says so.
    fn state_approvals(&self, _are_off: bool) {}
    /// The agent of a session ended its work and waits for its owner. Best effort.
    async fn work_finished(&self) {}
    /// The server has a text of the session that asks its owner something. Best effort.
    async fn asked_in_text(&self) {}
    /// The agent has taken up (or the bridge has answered) all of `conversation` up to
    /// `seq`: its sender sees it as seen.
    fn mark_read(&self, conversation: ConversationId, seq: i64) -> Result<(), SdkError>;
    /// Live activity in `conversation`; fire and forget.
    async fn activity(
        &self,
        conversation: ConversationId,
        state: ActivityState,
        label: Option<&str>,
    ) -> Result<(), SdkError>;
    /// The agent's own display name and handle, for the control channel's status.
    async fn profile(&self) -> Option<(String, String)> {
        None
    }
    /// The agent's owner as people see it: their display name and handle, from the
    /// agent's own profile (`owner_display_name`, `owner_handle`).
    async fn owner_name(&self) -> Option<(String, String)> {
        None
    }
    /// The agent's relationship with `user`, as the server says (`None` when unknown).
    async fn contact_state(&self, _user: UserId) -> Result<ContactState, SdkError> {
        Ok(ContactState::None)
    }
    /// Drops the connection and signs in again with a fresh assertion, then connects.
    async fn reconnect(&self) -> Result<(), SdkError> {
        Err(SdkError::Invalid("reconnect is not available".into()))
    }
    /// The verified user with `handle` (without the `@`).
    async fn lookup(&self, _handle: &str) -> Result<Peer, SdkError> {
        Err(not_available("lookup"))
    }
    /// The profiles among `users` the agent may see.
    async fn peers(&self, _users: Vec<UserId>) -> Result<Vec<Peer>, SdkError> {
        Err(not_available("profiles"))
    }
    /// Asks `user` to become a contact; the relationship now.
    async fn request_contact(&self, _user: UserId) -> Result<ContactState, SdkError> {
        Err(not_available("request_contact"))
    }
    /// The direct conversation with `peer`, opened as an agent action (the owner's
    /// outgoing policy for chats applies when it is new).
    async fn open_direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        self.direct(peer).await
    }
    /// The direct conversation with `peer` if there is one; never opens it (opening a
    /// chat is a gated action, only `send_message` does that).
    async fn existing_direct(&self, _peer: UserId) -> Result<Option<ConversationId>, SdkError> {
        Err(not_available("conversations"))
    }
    /// Whether `conversation` is the direct conversation with `peer`; never opens one.
    /// `None`: not even the server says what kind of conversation it is.
    async fn is_direct(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError>;
    /// The agent's chats, also hidden ones, each with the `seq` of its last entry.
    async fn chats(&self) -> Result<Vec<(ConversationId, i64)>, SdkError> {
        Err(not_available("conversations"))
    }
    /// The texts in the conversation `id` from the first to the last `seq`, as the server
    /// has them.
    async fn texts_in(&self, id: ConversationId, at: Range) -> Result<Vec<Message>, SdkError>;
    /// Whether the agent is a member of the group `group` (`false` when unknown).
    async fn is_group_member(&self, _group: ConversationId) -> Result<bool, SdkError> {
        Err(not_available("conversations"))
    }
    /// Creates a group of `members`; its id.
    async fn create_group(
        &self,
        _title: &str,
        _members: Vec<UserId>,
    ) -> Result<ConversationId, SdkError> {
        Err(not_available("create_group"))
    }
    /// Adds `users` to the group `group`.
    async fn add_members(
        &self,
        _group: ConversationId,
        _users: Vec<UserId>,
    ) -> Result<(), SdkError> {
        Err(not_available("add_members"))
    }
    /// The agent's settings, as its owner set them.
    async fn agent_settings(&self) -> Result<AgentSettings, SdkError> {
        Err(not_available("agent_settings"))
    }
    /// The other sessions of the agent's owner; an error for an agent that is of no session.
    async fn other_sessions(&self) -> Result<Vec<OtherSession>, SdkError> {
        Err(not_available("sessions"))
    }
    /// The agent's actions waiting for its owner and those resolved lately, oldest first.
    async fn outgoing_actions(&self) -> Result<Vec<OutgoingAction>, SdkError> {
        Err(not_available("outgoing_actions"))
    }
    /// The stored `conversation`'s audit notice: `None` when it is not stored, `Some(None)`
    /// while audit is off.
    fn audit(&self, _conversation: ConversationId) -> Option<Option<AuditDisclosure>> {
        None
    }
    /// The agent's own stored audit status (`None` while audit is off).
    fn audit_status(&self) -> Option<AuditSelf> {
        None
    }
    /// The full image of `attachment` on `message` (its size and SHA-256 checked).
    async fn download_attachment(
        &self,
        _message: MessageId,
        _attachment: AttachmentId,
    ) -> Result<Vec<u8>, SdkError> {
        Err(not_available("attachments"))
    }
    /// Queues a message of `images` (checked already) with `caption` in `conversation`.
    async fn send_images(
        &self,
        _conversation: ConversationId,
        _images: Vec<ImageUpload>,
        _caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        Err(not_available("attachments"))
    }
    /// Saves the file `attachment` of `message` in `directory` under its cleaned name, never
    /// over another file, once its size and SHA-256 check out; the path. A file still being
    /// scanned fails with `scan_pending`, a blocked one with `blocked_content`, one that does
    /// not match its checksum with `integrity_error`.
    async fn save_attachment(
        &self,
        _message: MessageId,
        _attachment: AttachmentId,
        _directory: &Path,
    ) -> Result<PathBuf, SdkError> {
        Err(not_available("attachments"))
    }
    /// Where the scan of `attachment` stands on the stored message `seq` of `conversation`;
    /// `None` when that is not stored.
    async fn scan_state(
        &self,
        _conversation: ConversationId,
        _seq: i64,
        _attachment: AttachmentId,
    ) -> Option<ScanState> {
        None
    }
    /// The largest file the server takes, when it says.
    fn max_file_bytes(&self) -> Option<u64> {
        None
    }
    /// Queues a message of `files` (read when uploaded) with `caption` in `conversation`.
    async fn send_files(
        &self,
        _conversation: ConversationId,
        _files: Vec<OutgoingFile>,
        _caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        Err(not_available("attachments"))
    }
}

fn not_available(what: &str) -> SdkError {
    SdkError::Invalid(format!("{what} is not available"))
}

/// Signs the client in again and connects it (see [`Messenger::reconnect`]).
pub type Reconnect =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), SdkError>> + Send>> + Send + Sync>;

/// A [`Messenger`] over a signed-in client.
pub struct SdkMessenger {
    client: Client,
    me: UserId,
    reconnect: Option<Reconnect>,
    trail: Trail,
    listing: kinds::Listing,
    outgoing: Outgoing,
}

impl SdkMessenger {
    /// `NotSignedIn` when the client has no signed-in account.
    pub fn new(client: Client) -> Result<Self, SdkError> {
        let me = client.account()?.ok_or(SdkError::NotSignedIn)?.user_id;
        let trail = Trail::new();
        trail.attach(Arc::new(client.clone()));
        Ok(Self {
            client,
            me,
            reconnect: None,
            trail,
            listing: kinds::Listing::default(),
            outgoing: Outgoing::default(),
        })
    }

    /// How [`Messenger::reconnect`] signs in again.
    pub fn with_reconnect(mut self, reconnect: Reconnect) -> Self {
        self.reconnect = Some(reconnect);
        self
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Forwards the client's events into a channel the core reads.
    pub fn forward(mut events: Events) -> mpsc::Receiver<Event> {
        let (sender, receiver) = mpsc::channel(EVENT_QUEUE);
        tokio::spawn(async move {
            while let Some(event) = events.next().await {
                if sender.send(event).await.is_err() {
                    return;
                }
            }
        });
        receiver
    }
}

#[async_trait::async_trait]
impl Messenger for SdkMessenger {
    fn me(&self) -> UserId {
        self.me
    }

    async fn owner(&self) -> Result<UserId, SdkError> {
        let profiles = self.client.profiles(vec![self.me]).await?;
        profiles
            .into_iter()
            .find(|profile| profile.user_id == self.me)
            .and_then(|profile| profile.owner_user_id)
            .ok_or_else(|| SdkError::Invalid("this account is not an owned agent".to_owned()))
    }

    async fn direct(&self, peer: UserId) -> Result<ConversationId, SdkError> {
        Ok(self.client.open_direct(peer).await?.id)
    }

    async fn owner_name(&self) -> Option<(String, String)> {
        let profiles = self.client.profiles(vec![self.me]).await.ok()?;
        let profile = profiles
            .into_iter()
            .find(|profile| profile.user_id == self.me)?;
        Some((profile.owner_display_name?, profile.owner_handle?))
    }

    fn send_rich(&self, conversation: ConversationId, body: &str) -> Result<ClientMsgId, SdkError> {
        let send = || Ok(self.client.send_rich(conversation, body)?.client_msg_id);
        self.outgoing.send(conversation, send)
    }

    fn edit_rich(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        body: &str,
    ) -> Result<ClientMsgId, SdkError> {
        self.outgoing.wrote();
        self.client.edit(conversation, id, body)
    }

    fn outgoing(&self) -> &Outgoing {
        &self.outgoing
    }

    fn send_text(&self, conversation: ConversationId, text: &str) -> Result<ClientMsgId, SdkError> {
        let send = || Ok(self.client.send(conversation, text)?.client_msg_id);
        self.outgoing.send(conversation, send)
    }

    fn state_approvals(&self, are_off: bool) {
        self.client.state_approvals(are_off);
    }

    async fn asked_in_text(&self) {
        if let Err(error) = self.client.asked_in_text().await {
            tracing::debug!(event = "asked_in_text_failed", code = error.code());
        }
    }

    async fn work_finished(&self) {
        if let Err(error) = self.client.work_finished().await {
            tracing::debug!(event = "work_finished_failed", code = error.code());
        }
    }

    fn mark_read(&self, conversation: ConversationId, seq: i64) -> Result<(), SdkError> {
        self.client.mark_read(conversation, seq)
    }

    async fn activity(
        &self,
        conversation: ConversationId,
        state: ActivityState,
        label: Option<&str>,
    ) -> Result<(), SdkError> {
        self.client.send_activity(conversation, state, label).await
    }

    async fn profile(&self) -> Option<(String, String)> {
        let profiles = match self.client.profiles(vec![self.me]).await {
            Ok(profiles) => profiles,
            Err(error) => {
                tracing::debug!(event = "profile_failed", code = error.code());
                return None;
            }
        };
        profiles
            .into_iter()
            .find(|profile| profile.user_id == self.me)
            .map(|profile| (profile.display_name, profile.handle))
    }

    async fn reconnect(&self) -> Result<(), SdkError> {
        match &self.reconnect {
            Some(reconnect) => reconnect().await,
            None => Err(SdkError::Invalid("reconnect is not available".into())),
        }
    }

    async fn contact_state(&self, user: UserId) -> Result<ContactState, SdkError> {
        let contacts = self.client.list_contacts().await?;
        Ok(contacts
            .into_iter()
            .find(|contact| contact.user_id == user)
            .map_or(ContactState::None, |contact| contact.state))
    }

    async fn lookup(&self, handle: &str) -> Result<Peer, SdkError> {
        self.client.lookup(handle).await.map(Peer::from)
    }

    async fn peers(&self, users: Vec<UserId>) -> Result<Vec<Peer>, SdkError> {
        let profiles = self.client.profiles(users).await?;
        Ok(profiles.into_iter().map(Peer::from).collect())
    }

    async fn request_contact(&self, user: UserId) -> Result<ContactState, SdkError> {
        Ok(self.client.request_contact(user).await?.state)
    }

    async fn is_group_member(&self, group: ConversationId) -> Result<bool, SdkError> {
        let is_group = |conversation: Option<push_sdk::Conversation>| {
            conversation.is_some_and(|conversation| conversation.kind == ConversationKind::Group)
        };
        if is_group(self.client.conversation(group)?) {
            return Ok(true);
        }
        // Not known on this device yet (created or joined since the last listing).
        let listed = self.client.list_conversations().await?;
        Ok(is_group(
            listed
                .into_iter()
                .find(|conversation| conversation.id == group),
        ))
    }

    async fn existing_direct(&self, peer: UserId) -> Result<Option<ConversationId>, SdkError> {
        let find = |conversations: Vec<push_sdk::Conversation>| {
            conversations
                .into_iter()
                .find(|conversation| {
                    conversation.kind == ConversationKind::Direct && conversation.peer == Some(peer)
                })
                .map(|conversation| conversation.id)
        };
        if let Some(found) = find(self.client.conversations()?) {
            return Ok(Some(found));
        }
        // Not known on this device yet (opened since the last listing).
        Ok(find(self.client.list_conversations().await?))
    }

    async fn is_direct(
        &self,
        conversation: ConversationId,
        peer: UserId,
    ) -> Result<Option<bool>, SdkError> {
        let client = &self.client;
        self.listing.is_direct(client, conversation, peer).await
    }

    async fn chats(&self) -> Result<Vec<(ConversationId, i64)>, SdkError> {
        let chats = self.client.list_conversations_with(true).await?;
        Ok(chats.iter().map(|chat| (chat.id, chat.last_seq)).collect())
    }

    async fn texts_in(&self, id: ConversationId, at: Range) -> Result<Vec<Message>, SdkError> {
        history::texts_in(&self.client, id, at).await
    }

    async fn create_group(
        &self,
        title: &str,
        members: Vec<UserId>,
    ) -> Result<ConversationId, SdkError> {
        self.client.create_group(title, members).await
    }

    async fn add_members(&self, group: ConversationId, users: Vec<UserId>) -> Result<(), SdkError> {
        self.client.add_members(group, users).await
    }

    async fn agent_settings(&self) -> Result<AgentSettings, SdkError> {
        self.client.agent_settings().await
    }

    async fn other_sessions(&self) -> Result<Vec<OtherSession>, SdkError> {
        self.client.other_sessions().await
    }

    async fn outgoing_actions(&self) -> Result<Vec<OutgoingAction>, SdkError> {
        self.client.outgoing_actions().await
    }

    fn audit(&self, conversation: ConversationId) -> Option<Option<AuditDisclosure>> {
        Some(self.client.conversation(conversation).ok()??.audit)
    }

    fn audit_status(&self) -> Option<AuditSelf> {
        self.client.audit_status().ok()?
    }

    async fn download_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
    ) -> Result<Vec<u8>, SdkError> {
        self.client.download_attachment(message, attachment).await
    }

    async fn send_images(
        &self,
        conversation: ConversationId,
        images: Vec<ImageUpload>,
        caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        self.outgoing
            .attached(conversation, async {
                let sent = self.client.send_images(conversation, images, caption).await;
                sent.map(|message| message.client_msg_id)
            })
            .await
    }

    async fn save_attachment(
        &self,
        message: MessageId,
        attachment: AttachmentId,
        directory: &Path,
    ) -> Result<PathBuf, SdkError> {
        self.client
            .save_attachment(message, attachment, directory)
            .await
    }

    async fn scan_state(
        &self,
        conversation: ConversationId,
        seq: i64,
        attachment: AttachmentId,
    ) -> Option<ScanState> {
        let stored = self
            .client
            .messages(conversation, Some(seq.saturating_add(1)), 1)
            .ok()?;
        let message = stored
            .into_iter()
            .find(|message| message.seq == Some(seq))?;
        let found = message.attachments.iter().find(|a| a.id == attachment);
        found.map(|attachment| attachment.scan_state)
    }

    fn max_file_bytes(&self) -> Option<u64> {
        self.client.attachment_max_file_bytes()
    }

    async fn send_files(
        &self,
        conversation: ConversationId,
        files: Vec<OutgoingFile>,
        caption: &str,
    ) -> Result<ClientMsgId, SdkError> {
        self.outgoing
            .attached(conversation, async {
                let sent = self.client.send_files(conversation, files, caption).await;
                sent.map(|message| message.client_msg_id)
            })
            .await
    }
}

mod fake;
pub(crate) use fake::wait;
pub use fake::{TestMessenger, server_error, settings};

#[cfg(test)]
mod sdk_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = r#"{"tpl":"agent.reply@1","params":{"text":"hi"},"fallback":"hi"}"#;

    #[tokio::test]
    async fn sends_are_echoed_then_stored() {
        let (messenger, mut events) = TestMessenger::new();
        let conversation = messenger.conversation();
        let id = messenger.send_rich(conversation, REPLY).unwrap();
        let Some(Event::MessageAdded(echo)) = events.recv().await else {
            panic!("the local echo");
        };
        assert_eq!((echo.client_msg_id, echo.sender_id), (id, messenger.me()));
        assert_eq!(echo.seq, None);
        let Some(Event::MessageSent(sent)) = events.recv().await else {
            panic!("stored");
        };
        assert_eq!(sent.client_msg_id, id);
        assert!(sent.seq.is_some() && sent.message_id.is_some());
        assert_eq!(messenger.reply_texts(), ["hi"]);
    }

    #[tokio::test]
    async fn a_refused_rich_send_fails() {
        let (messenger, mut events) = TestMessenger::new();
        messenger.fail_next_rich(SdkError::Invalid("no".into()));
        let id = messenger
            .send_rich(messenger.conversation(), REPLY)
            .unwrap();
        events.recv().await;
        let Some(Event::SendFailed {
            client_msg_id,
            error,
            ..
        }) = events.recv().await
        else {
            panic!("refused");
        };
        assert_eq!((client_msg_id, error.code()), (id, "invalid"));
    }

    #[test]
    fn bodies_that_do_not_fit_their_template_are_invalid() {
        let (messenger, _events) = TestMessenger::new();
        let unknown = r#"{"tpl":"agent.nope@1","params":{},"fallback":"x"}"#;
        assert!(
            messenger
                .send_rich(messenger.conversation(), unknown)
                .is_err()
        );
        let missing = r#"{"tpl":"agent.approval@1","params":{},"fallback":"x"}"#;
        assert!(
            messenger
                .send_rich(messenger.conversation(), missing)
                .is_err()
        );
        assert!(messenger.calls().is_empty());
    }

    #[tokio::test]
    async fn answers_name_the_stored_card() {
        let (messenger, mut events) = TestMessenger::new();
        let id = messenger
            .send_rich(messenger.conversation(), REPLY)
            .unwrap();
        events.recv().await;
        let Some(Event::MessageSent(card)) = events.recv().await else {
            panic!("stored");
        };
        let answer = messenger.answer(id, &["approve"]);
        let body: serde_json::Value =
            serde_json::from_str(answer.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["card"], card.message_id.unwrap().to_string());
        assert_eq!(answer.sender_id, messenger.owner_id());
        assert_eq!(answer.kind, MessageKind::Answer);
    }

    #[test]
    fn activities_fold_repeats() {
        let (messenger, _events) = TestMessenger::new();
        for (state, label) in [
            (ActivityState::Working, Some("thinking")),
            (ActivityState::Working, Some("thinking")),
            (ActivityState::Idle, None),
        ] {
            messenger.record(Call::Activity {
                conversation: messenger.conversation(),
                state,
                label: label.map(str::to_owned),
            });
        }
        assert_eq!(
            messenger.activities(),
            [
                (ActivityState::Working, Some("thinking".to_owned())),
                (ActivityState::Idle, None)
            ]
        );
    }
}
