//! The scenarios' world: a `Messaging` service over a backend's store, a manual clock and
//! a recording notifier.

use std::sync::Arc;

use chrono::{TimeZone, Utc};
use push_domain::{
    AgentPolicy, ClientMsgId, Clock, ComputerId, ContentType, Conversation, ConversationId,
    DeleteMessage, DeviceId, DomainResult, EditText, Entry, Event, ManualClock, Member, MessageId,
    MessageRef, Messaging, OutgoingPolicy, OutgoingPolicyChange, Policy, RecordingNotifier,
    SendMessage, SendReceipt, SendText, Store, SystemEvent, Tx, UserId,
};

use crate::Backend;

pub type Svc<S> = Messaging<S, Arc<ManualClock>, Arc<RecordingNotifier>>;

/// A verified user and one of their devices.
#[derive(Debug, Clone, Copy)]
pub struct Person {
    pub user: UserId,
    pub device: DeviceId,
}

pub struct World<S> {
    pub svc: Svc<S>,
    pub store: S,
    pub clock: Arc<ManualClock>,
    pub notifier: Arc<RecordingNotifier>,
}

impl<S: Store + Clone> World<S> {
    /// A world over a new store from `backend`, with the default policy.
    pub async fn new<B: Backend<Store = S>>(backend: &B) -> Self {
        Self::with_policy(backend, Policy::default()).await
    }

    pub async fn with_policy<B: Backend<Store = S>>(backend: &B, policy: Policy) -> Self {
        Self::build(backend, policy, false).await
    }

    /// A world whose service accepts sends with attachments.
    pub async fn with_attachments<B: Backend<Store = S>>(backend: &B) -> Self {
        Self::build(backend, Policy::default(), true).await
    }

    async fn build<B: Backend<Store = S>>(backend: &B, policy: Policy, attachments: bool) -> Self {
        let clock = Arc::new(ManualClock::new(
            Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap(),
        ));
        let notifier = Arc::new(RecordingNotifier::default());
        let store = backend.store().await;
        let svc = Messaging::with_policy(
            store.clone(),
            Arc::clone(&clock),
            Arc::clone(&notifier),
            policy,
        )
        .with_attachments(attachments);
        Self {
            svc,
            store,
            clock,
            notifier,
        }
    }

    /// Identifies `device` of `user` with an access token issued now.
    pub async fn identify(&self, device: DeviceId, user: UserId) -> DomainResult<()> {
        self.svc.identify(device, user, self.clock.now()).await
    }

    /// The delivery position of a device, read straight from the store.
    pub async fn position(&self, device: DeviceId, conversation: ConversationId) -> Option<i64> {
        let mut tx = self.store.begin().await.unwrap();
        let position = tx.get_cursor(device, conversation).await.unwrap();
        tx.rollback().await.unwrap();
        position
    }

    /// A conversation row, read straight from the store.
    pub async fn conversation(&self, id: ConversationId) -> Conversation {
        let mut tx = self.store.begin().await.unwrap();
        let conversation = tx.get_conversation(id).await.unwrap().unwrap();
        tx.rollback().await.unwrap();
        conversation
    }

    /// A member row, read straight from the store.
    pub async fn member(&self, conversation: ConversationId, person: &Person) -> Option<Member> {
        let mut tx = self.store.begin().await.unwrap();
        let member = tx.get_member(conversation, person.user).await.unwrap();
        tx.rollback().await.unwrap();
        member
    }

    /// Replaces a member row directly in the store, to set up visibility ranges that the
    /// Plan 1 API cannot create yet.
    pub async fn set_visibility(
        &self,
        conversation: ConversationId,
        user: UserId,
        visible_from_seq: i64,
        left_at_seq: Option<i64>,
    ) {
        let mut tx = self.store.begin().await.unwrap();
        let mut member = tx.get_member(conversation, user).await.unwrap().unwrap();
        member.visible_from_seq = visible_from_seq;
        member.left_at_seq = left_at_seq;
        tx.insert_member(member).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Registers a verified user with one device.
    pub async fn person(&self) -> Person {
        let person = Person {
            user: UserId::new(),
            device: DeviceId::new(),
        };
        self.svc.register_user(person.user).await.unwrap();
        self.svc
            .register_device(person.device, person.user)
            .await
            .unwrap();
        person
    }

    /// Registers a verified user with one device, enrolled as `owner`'s agent: an
    /// accepted contact of the owner, and an agent to the templates' sender rules.
    pub async fn agent(&self, owner: &Person) -> Person {
        let agent = self.person().await;
        self.svc.enroll_agent(owner.user, agent.user).await.unwrap();
        agent
    }

    /// Registers a verified user with one device as the agent of a session on a computer of
    /// `owner`.
    pub async fn session_agent(&self, owner: &Person) -> Person {
        let agent = self.person().await;
        self.svc
            .enroll_session_agent(owner.user, agent.user, ComputerId::new())
            .await
            .unwrap();
        agent
    }

    /// [`Self::agent`], whose owner allows its contact requests and new chats (spec
    /// 2026-11-09 proactive agents: by default they wait for the owner), as agents had
    /// them before outgoing policies.
    pub async fn free_agent(&self, owner: &Person) -> Person {
        let agent = self.agent(owner).await;
        let change = OutgoingPolicyChange {
            requests: Some(OutgoingPolicy::Allowed),
            chats: Some(OutgoingPolicy::Allowed),
            ..OutgoingPolicyChange::default()
        };
        self.svc
            .set_outgoing_policy(owner.user, agent.user, change)
            .await
            .unwrap();
        agent
    }

    /// The entry with this message id, read straight from the store.
    pub async fn entry(&self, conversation: ConversationId, message: MessageId) -> Entry {
        let mut tx = self.store.begin().await.unwrap();
        let entry = tx
            .entry_by_message_id(conversation, message)
            .await
            .unwrap()
            .unwrap();
        tx.rollback().await.unwrap();
        entry
    }

    /// Registers another device for an existing person.
    pub async fn add_device(&self, person: &Person) -> DeviceId {
        let device = DeviceId::new();
        self.svc.register_device(device, person.user).await.unwrap();
        device
    }

    /// Makes two people accepted contacts.
    pub async fn befriend(&self, a: &Person, b: &Person) {
        self.svc.contact_request(a.user, b.user).await.unwrap();
        self.svc.contact_accept(b.user, a.user).await.unwrap();
    }

    /// Makes two people contacts and opens their direct conversation.
    pub async fn direct_chat(&self, a: &Person, b: &Person) -> ConversationId {
        self.befriend(a, b).await;
        self.svc.open_direct(a.user, b.user).await.unwrap()
    }

    /// Two agents of `owner` in a direct chat.
    pub async fn agents_chat(&self, owner: &Person) -> (Person, Person, ConversationId) {
        let one = self.free_agent(owner).await;
        let two = self.open_agent(owner).await;
        let chat = self.chat_with_open_agent(&one, &two).await;
        (one, two, chat)
    }

    /// [`Self::free_agent`], which other agents of `owner` become contacts of by asking.
    pub async fn open_agent(&self, owner: &Person) -> Person {
        let agent = self.free_agent(owner).await;
        self.svc
            .set_agent_policy(owner.user, agent.user, AgentPolicy::AutoOwn)
            .await
            .unwrap();
        agent
    }

    /// Makes `from` a contact of an [`Self::open_agent`] of the same owner and opens their
    /// direct conversation.
    pub async fn chat_with_open_agent(&self, from: &Person, agent: &Person) -> ConversationId {
        self.svc
            .contact_request(from.user, agent.user)
            .await
            .unwrap();
        self.svc.open_direct(from.user, agent.user).await.unwrap()
    }

    /// Makes `admin` a contact of every other member and creates a group titled "Group".
    pub async fn group(&self, admin: &Person, members: &[&Person]) -> ConversationId {
        for member in members {
            self.befriend(admin, member).await;
        }
        let ids: Vec<UserId> = members.iter().map(|member| member.user).collect();
        self.svc
            .create_group(admin.user, "Group", &ids)
            .await
            .unwrap()
    }

    /// Sends a text message and expects it to succeed.
    pub async fn send(
        &self,
        from: &Person,
        conversation: ConversationId,
        body: &str,
    ) -> SendReceipt {
        self.svc
            .send_text(text(from, conversation, body))
            .await
            .unwrap()
    }

    /// Edits a message by its server id and expects it to succeed.
    pub async fn edit(
        &self,
        from: &Person,
        conversation: ConversationId,
        target: &SendReceipt,
        body: &str,
    ) -> SendReceipt {
        self.svc
            .edit_text(edit(
                from,
                conversation,
                MessageRef::Id(target.message_id),
                body,
            ))
            .await
            .unwrap()
    }
}

/// A delete command with a fresh client message id.
pub fn delete(from: &Person, conversation: ConversationId, target: MessageRef) -> DeleteMessage {
    DeleteMessage {
        sender: from.user,
        device: from.device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        target,
    }
}

/// An edit command with a fresh client message id.
pub fn edit(
    from: &Person,
    conversation: ConversationId,
    target: MessageRef,
    body: &str,
) -> EditText {
    EditText {
        sender: from.user,
        device: from.device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        target,
        body: body.as_bytes().to_vec(),
        client_ts: None,
    }
}

/// A send command of any content type with a fresh client message id.
pub fn message(
    from: &Person,
    conversation: ConversationId,
    content_type: ContentType,
    body: &str,
) -> SendMessage {
    SendMessage {
        sender: from.user,
        device: from.device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        content_type,
        body: body.as_bytes().to_vec(),
        client_ts: None,
        attachments: Vec::new(),
        files_allowed: true,
        correlation: None,
        approvals_off: None,
    }
}

/// A send command with a fresh client message id.
pub fn text(from: &Person, conversation: ConversationId, body: &str) -> SendText {
    SendText {
        sender: from.user,
        device: from.device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        body: body.as_bytes().to_vec(),
        client_ts: None,
    }
}

pub fn bodies(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| String::from_utf8(entry.body.clone().unwrap_or_default()).unwrap())
        .collect()
}

pub fn seqs(entries: &[Entry]) -> Vec<i64> {
    entries.iter().map(|entry| entry.seq).collect()
}

/// The system events recorded by these entries; `None` for other entries.
pub fn system_events(entries: &[Entry]) -> Vec<Option<SystemEvent>> {
    entries
        .iter()
        .map(|entry| SystemEvent::decode(entry.body.as_deref().unwrap_or_default()))
        .collect()
}

/// The event that tells these people to sync.
pub fn entries_for(people: &[&Person]) -> Event {
    let mut users: Vec<UserId> = people.iter().map(|person| person.user).collect();
    users.sort();
    Event::EntriesAvailable { users }
}
