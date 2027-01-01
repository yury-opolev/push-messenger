//! The test messenger: a [`Messenger`] that records the core's calls and plays the server.

use super::*;

mod edits;
mod files;
mod trait_impl;

#[derive(Default)]
pub(super) struct Recorded {
    pub(super) calls: Vec<Call>,
    /// Peer → direct conversation.
    pub(super) conversations: HashMap<UserId, ConversationId>,
    /// The server ids of the agent's stored messages.
    pub(super) stored: HashMap<ClientMsgId, MessageId>,
    pub(super) next_seq: i64,
    /// The `seq` of each of the agent's stored messages.
    pub(super) stored_seqs: HashMap<ClientMsgId, i64>,
    /// The device that is signed in now.
    pub(super) device: Option<push_sdk::DeviceId>,
    /// The next edit is refused.
    pub(super) refuses_edit: bool,
    /// The id of the last edit.
    pub(super) last_edit: Option<ClientMsgId>,
    /// The next RICH sends the server refuses, with these errors.
    pub(super) refusals: Vec<SdkError>,
    /// The agent's relationships (None for anyone else).
    pub(super) contacts: HashMap<UserId, ContactState>,
    /// The users the server knows, by handle.
    pub(super) users: HashMap<String, Peer>,
    /// The groups the agent is a member of.
    pub(super) groups: HashSet<ConversationId>,
    /// What `outgoing_actions` answers.
    pub(super) outgoing: Vec<OutgoingAction>,
    /// What `other_sessions` answers; `None`: the agent is of no session.
    pub(super) sessions: Option<Vec<push_sdk::OtherSession>>,
    /// The next calls of a method (by its name) fail with these errors, in order.
    pub(super) failures: HashMap<&'static str, VecDeque<SdkError>>,
    /// The inbound policy `agent_settings` answers (`None`: the default, owner only).
    pub(super) inbound: Option<InboundPolicy>,
    /// The files policy `agent_settings` answers (`None`: the default, owner only).
    pub(super) files_policy: Option<InboundPolicy>,
    /// The owner's `chats` policy is not `allowed`: opening a direct chat that does not
    /// exist yet (with anyone but the owner) fails with this error.
    pub(super) chats_gate: Option<SdkError>,
    /// The full images of the attachments delivered, by id.
    pub(super) attachments: HashMap<AttachmentId, Vec<u8>>,
    /// The files delivered, by id: their names, bytes and where their scan stands.
    pub(super) files: HashMap<AttachmentId, files::Delivered>,
    /// Where the scan of an image stands, when the server scans images.
    pub(super) image_scans: HashMap<AttachmentId, ScanState>,
    /// The scan state the next delivered images start in.
    pub(super) next_image_scan: Option<ScanState>,
    /// The next downloads wait for these before they return.
    pub(super) download_holds: VecDeque<oneshot::Receiver<()>>,
    /// The next calls of a method (by its name) wait for these before they go on.
    pub(super) holds: HashMap<&'static str, VecDeque<oneshot::Receiver<()>>>,
    /// The bytes of each path a send of files named, read when it was asked.
    pub(super) sent_bytes: Vec<Vec<u8>>,
    /// What `max_file_bytes` answers.
    pub(super) max_file_bytes: Option<u64>,
    pub(super) script: script::Script,
    /// The read positions marked, in order.
    pub(super) reads: Vec<(ConversationId, i64)>,
    /// The audit state the SDK stored (see [`audit`]).
    pub(super) audit: audit::Stored,
    /// The ids the client would stamp on each send, in order.
    pub(super) stamps: Vec<Option<push_sdk::SendCorrelation>>,
    /// What the core said last about approvals, and what each text took along.
    pub(super) approvals_off: Option<bool>,
    pub(super) stated: Vec<Option<bool>>,
}

/// The agent's settings with `inbound` and `files`, the outgoing policies at the server's
/// defaults.
pub fn settings(inbound: InboundPolicy, files: InboundPolicy) -> AgentSettings {
    AgentSettings {
        inbound,
        requests: OutgoingPolicy::Ask,
        chats: OutgoingPolicy::Ask,
        groups: OutgoingPolicy::Off,
        calls: OutgoingPolicy::Off,
        files,
    }
}

/// A [`Messenger`] for tests: records every call, plays the server (each send is stored
/// at once and reported as `MessageSent`, unless [`TestMessenger::fail_next_rich`]) and
/// injects the owner's and strangers' messages into the core's event channel.
pub struct TestMessenger {
    me: UserId,
    owner: UserId,
    events: mpsc::Sender<Event>,
    recorded: Mutex<Recorded>,
    changed: Notify,
    pub(super) trail: Trail,
}

impl TestMessenger {
    /// The messenger and the event channel to hand to the core.
    pub fn new() -> (Arc<Self>, mpsc::Receiver<Event>) {
        let (events, receiver) = mpsc::channel(EVENT_QUEUE);
        let owner = UserId::new();
        let mut recorded = Recorded::default();
        recorded.users.insert(
            "test-owner".to_owned(),
            Peer {
                user_id: owner,
                handle: "test-owner".to_owned(),
                agent: false,
                owner: None,
                name: String::new(),
                is_session: false,
                connected_since_ms: None,
            },
        );
        let messenger = Self {
            me: UserId::new(),
            owner,
            events,
            recorded: Mutex::new(recorded),
            changed: Notify::new(),
            trail: Trail::new(),
        };
        (Arc::new(messenger), receiver)
    }

    /// The next device of the same agent: the server has what it had before.
    pub fn next_device(&self) -> (Arc<Self>, mpsc::Receiver<Event>) {
        let (events, receiver) = mpsc::channel(EVENT_QUEUE);
        let before = self.lock();
        let recorded = Recorded {
            conversations: before.conversations.clone(),
            next_seq: before.next_seq,
            contacts: before.contacts.clone(),
            users: before.users.clone(),
            files: before.files.clone(),
            files_policy: before.files_policy,
            script: before.script.on_the_server(),
            ..Recorded::default()
        };
        let messenger = Self {
            me: self.me,
            owner: self.owner,
            events,
            recorded: Mutex::new(recorded),
            changed: Notify::new(),
            trail: Trail::new(),
        };
        (Arc::new(messenger), receiver)
    }

    /// A user the server knows by `handle` (a person, or an agent of another owner);
    /// returns their id.
    pub fn add_user(&self, handle: &str, agent: bool) -> UserId {
        let user_id = UserId::new();
        self.lock().users.insert(
            handle.to_owned(),
            Peer {
                user_id,
                handle: handle.to_owned(),
                agent,
                owner: agent.then(UserId::new),
                name: String::new(),
                is_session: false,
                connected_since_ms: None,
            },
        );
        user_id
    }

    /// An agent the server knows by `handle` whose owner is `owner`; returns its id.
    pub fn add_agent(&self, handle: &str, owner: UserId) -> UserId {
        let user_id = UserId::new();
        self.lock().users.insert(
            handle.to_owned(),
            Peer {
                user_id,
                handle: handle.to_owned(),
                agent: true,
                owner: Some(owner),
                name: String::new(),
                is_session: false,
                connected_since_ms: None,
            },
        );
        user_id
    }

    /// Another session of the owner, an accepted contact that is called `name`; returns its id.
    pub fn add_session(&self, handle: &str, name: &str) -> UserId {
        let user_id = self.add_agent(handle, self.owner);
        self.set_contact(user_id, ContactState::Accepted);
        let mut recorded = self.lock();
        let peer = recorded.users.get_mut(handle).expect("just added");
        name.clone_into(&mut peer.name);
        peer.is_session = true;
        peer.connected_since_ms = Some(0);
        user_id
    }

    /// The server says no more that the agent `handle` is a session.
    pub fn make_no_session(&self, handle: &str) {
        let mut recorded = self.lock();
        let peer = recorded.users.get_mut(handle).expect("a user");
        peer.is_session = false;
    }

    /// Since when the computer of the session `user` is connected; `None`: it is not.
    pub fn connect_computer(&self, user: UserId, since_ms: Option<i64>) {
        let mut recorded = self.lock();
        let mut users = recorded.users.values_mut();
        let peer = users.find(|peer| peer.user_id == user).expect("a user");
        peer.connected_since_ms = since_ms;
    }

    /// The session `sender` writes `text`, and says whether its approvals are off.
    pub fn says_stated(&self, sender: UserId, text: &str, approvals_off: bool) -> Message {
        let conversation = self.conversation_with(sender);
        let mut message = self.message(conversation, sender, MessageKind::Text, text);
        message.approvals_off = Some(approvals_off);
        self.inject(Event::MessageAdded(message.clone()));
        message
    }

    /// `sender` sends the card `body` to the agent.
    pub fn sends_card(&self, sender: UserId, body: &str) {
        let conversation = self.conversation_with(sender);
        let message = self.message(conversation, sender, MessageKind::Rich, body);
        self.inject(Event::MessageAdded(message));
    }

    /// What was said about approvals when each text was sent, in order.
    pub fn stated(&self) -> Vec<Option<bool>> {
        self.lock().stated.clone()
    }

    /// What `agent_settings` answers from now on: `inbound`.
    pub fn set_inbound(&self, inbound: InboundPolicy) {
        self.lock().inbound = Some(inbound);
    }

    /// The owner changes the inbound policy: stored, and reported to the core.
    pub fn change_inbound(&self, inbound: InboundPolicy) {
        self.set_inbound(inbound);
        self.inject(Event::AgentSettingsChanged(self.settings_now()));
    }

    /// What `agent_settings` answers from now on: the files policy `files`.
    pub fn set_files_policy(&self, files: InboundPolicy) {
        self.lock().files_policy = Some(files);
    }

    /// The owner changes the files policy: stored, and reported to the core.
    pub fn change_files_policy(&self, files: InboundPolicy) {
        self.set_files_policy(files);
        self.inject(Event::AgentSettingsChanged(self.settings_now()));
    }

    /// The settings as stored now.
    pub(super) fn settings_now(&self) -> AgentSettings {
        let recorded = self.lock();
        let inbound = recorded.inbound.unwrap_or(InboundPolicy::OwnerOnly);
        settings(
            inbound,
            recorded.files_policy.unwrap_or(InboundPolicy::OwnerOnly),
        )
    }

    /// A group the agent is a member of.
    pub fn add_group(&self) -> ConversationId {
        let group = ConversationId::new();
        self.lock().groups.insert(group);
        group
    }

    /// The next call of `method` (`lookup`, `request_contact`, `open_direct`, `send_rich`,
    /// `create_group`, `add_members`, `outgoing_actions`, `agent_settings`) fails with
    /// `error`. `text`: the server refuses the next plain text after it was queued.
    pub fn fail_next(&self, method: &'static str, error: SdkError) {
        self.lock()
            .failures
            .entry(method)
            .or_default()
            .push_back(error);
    }

    /// As the server with the owner's `chats` policy at `ask` or `off`: from now on,
    /// opening a direct chat that does not exist yet fails with `error` (e.g.
    /// `waiting_for_owner`, which also leaves a waiting action for the owner).
    pub fn gate_chats(&self, error: SdkError) {
        self.lock().chats_gate = Some(error);
    }

    /// Whether a direct chat with `peer` exists (without creating it).
    pub fn has_direct(&self, peer: UserId) -> bool {
        self.lock().conversations.contains_key(&peer)
    }

    /// The peers the agent asked the server to open a direct chat with, in order.
    pub fn opened_directs(&self) -> Vec<UserId> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::OpenDirect { peer } => Some(peer),
                _ => None,
            })
            .collect()
    }

    /// The agent is of a session, and these are the owner's others.
    pub fn set_sessions(&self, sessions: Vec<push_sdk::OtherSession>) {
        self.lock().sessions = Some(sessions);
    }

    /// What `outgoing_actions` answers from now on.
    pub fn set_outgoing(&self, actions: Vec<OutgoingAction>) {
        self.lock().outgoing = actions;
    }

    pub(super) fn failure(&self, method: &'static str) -> Option<SdkError> {
        self.lock()
            .failures
            .get_mut(method)
            .and_then(VecDeque::pop_front)
    }

    pub fn owner_id(&self) -> UserId {
        self.owner
    }

    /// The direct conversation with `peer` (created on first use).
    pub fn conversation_with(&self, peer: UserId) -> ConversationId {
        *self.lock().conversations.entry(peer).or_default()
    }

    /// The direct conversation with the owner.
    pub fn conversation(&self) -> ConversationId {
        self.conversation_with(self.owner)
    }

    /// The next RICH send is refused by the server with `error` (`Event::SendFailed`).
    pub fn fail_next_rich(&self, error: SdkError) {
        self.lock().refusals.push(error);
    }

    /// Delivers `event` to the core.
    pub fn inject(&self, event: Event) {
        self.events
            .try_send(event)
            .expect("the core reads its events");
    }

    /// A message delivered from `sender` in `conversation`, with the next `seq`.
    pub fn message(
        &self,
        conversation: ConversationId,
        sender: UserId,
        kind: MessageKind,
        body: &str,
    ) -> Message {
        let seq = self.next_seq();
        Message {
            conversation_id: conversation,
            client_msg_id: ClientMsgId::new(),
            message_id: Some(MessageId::new()),
            seq: Some(seq),
            sender_id: sender,
            kind,
            body: Some(body.to_owned()),
            client_ts: None,
            server_ts: Some(now_us()),
            edited_at: None,
            deleted: false,
            status: MessageStatus::Received,
            answer_seq: None,
            card_seq: None,
            approvals_off: None,
            attachments: Vec::new(),
        }
    }

    /// The owner writes `text` to the agent; returns the delivered message.
    pub fn owner_says(&self, text: &str) -> Message {
        self.says(self.owner, text)
    }

    /// `sender` writes `text` in their direct conversation with the agent.
    pub fn says(&self, sender: UserId, text: &str) -> Message {
        let conversation = self.conversation_with(sender);
        let message = self.message(conversation, sender, MessageKind::Text, text);
        self.inject(Event::MessageAdded(message.clone()));
        message
    }

    /// The owner sends `images` (`(media type, bytes)`, the type as the server says it)
    /// with `caption`; returns the delivered message. Their full images are what
    /// `download_attachment` gives.
    pub fn owner_sends_images(&self, caption: &str, images: &[(&str, Vec<u8>)]) -> Message {
        self.sends_images(self.owner, caption, images)
    }

    /// `sender` sends `images` with `caption` in their direct conversation with the
    /// agent (see [`TestMessenger::owner_sends_images`]).
    pub fn sends_images(
        &self,
        sender: UserId,
        caption: &str,
        images: &[(&str, Vec<u8>)],
    ) -> Message {
        self.sends_mixed(sender, caption, images, &[])
    }

    /// The next call of `method` (`lookup`) waits until the sender is used or dropped.
    pub fn hold_next(&self, method: &'static str) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.lock().holds.entry(method).or_default().push_back(hold);
        release
    }

    /// What `max_file_bytes` answers from now on.
    pub fn set_max_file_bytes(&self, bytes: u64) {
        self.lock().max_file_bytes = Some(bytes);
    }

    /// Waits for the hold on the next call of `method`, if a test put one.
    pub(super) async fn held(&self, method: &'static str) {
        let hold = self
            .lock()
            .holds
            .get_mut(method)
            .and_then(VecDeque::pop_front);
        if let Some(hold) = hold {
            let _ = hold.await;
        }
    }

    /// The next download (recorded at once) returns only once the sender is used or
    /// dropped.
    pub fn hold_next_download(&self) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.lock().download_holds.push_back(hold);
        release
    }

    /// The images sent: `(conversation, images, caption)`.
    pub fn sent_images(&self) -> Vec<(ConversationId, Vec<ImageUpload>, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendImages {
                    conversation,
                    images,
                    caption,
                } => Some((conversation, images, caption)),
                _ => None,
            })
            .collect()
    }

    /// Sets the agent's relationship with `user`.
    pub fn set_contact(&self, user: UserId, state: ContactState) {
        self.lock().contacts.insert(user, state);
    }

    /// `sender` answers the agent's card `card` (a `ClientMsgId` the core sent) with
    /// `values`, in the owner's conversation.
    pub fn answer_as(&self, sender: UserId, card: ClientMsgId, values: &[&str]) -> Message {
        self.answer_in(self.conversation(), sender, card, values)
    }

    /// `sender` answers the agent's card `card` with `values` in `conversation`.
    pub fn answer_in(
        &self,
        conversation: ConversationId,
        sender: UserId,
        card: ClientMsgId,
        values: &[&str],
    ) -> Message {
        let target = self
            .lock()
            .stored
            .get(&card)
            .copied()
            .expect("the card was stored");
        let body = json!({"card": target.to_string(), "values": values, "fallback": "answer"});
        let mut message =
            self.message(conversation, sender, MessageKind::Answer, &body.to_string());
        message.card_seq = Some(1);
        self.inject(Event::MessageAdded(message.clone()));
        message
    }

    /// The owner answers card `card` with `values`.
    pub fn answer(&self, card: ClientMsgId, values: &[&str]) -> Message {
        self.answer_as(self.owner, card, values)
    }

    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// The RICH bodies sent (not edits), in order: `(id, body)`.
    pub fn sent_rich(&self) -> Vec<(ClientMsgId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendRich { id, body, .. } => Some((id, body)),
                _ => None,
            })
            .collect()
    }

    /// The edits made: `(id, body)`.
    pub fn edits(&self) -> Vec<(ClientMsgId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::EditRich { id, body, .. } => Some((id, body)),
                _ => None,
            })
            .collect()
    }

    /// The plain texts sent: `(conversation, text)`.
    pub fn texts(&self) -> Vec<(ConversationId, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SendText {
                    conversation, text, ..
                } => Some((conversation, text)),
                _ => None,
            })
            .collect()
    }

    /// The activity sent, with repeats of the same state and label folded.
    pub fn activities(&self) -> Vec<(ActivityState, Option<String>)> {
        let mut shown: Vec<(ActivityState, Option<String>)> = Vec::new();
        for call in self.calls() {
            if let Call::Activity { state, label, .. } = call
                && shown.last() != Some(&(state, label.clone()))
            {
                shown.push((state, label));
            }
        }
        shown
    }

    /// The `text` of every `agent.reply@1` or `@2` sent (not edits), in order.
    pub fn reply_texts(&self) -> Vec<String> {
        self.sent_rich()
            .iter()
            .filter(|(_, body)| template(body).starts_with("agent.reply@"))
            .filter_map(|(_, body)| param(body, "text"))
            .collect()
    }

    /// Waits until `done` holds for the calls so far; panics after 60 s.
    pub async fn wait_until(&self, what: &str, done: impl Fn(&[Call]) -> bool) {
        wait(&self.changed, what, || done(&self.calls())).await;
    }

    pub(super) fn record(&self, call: Call) {
        self.lock().calls.push(call);
        self.changed.notify_waiters();
    }

    pub(super) fn stored_seq(&self, id: ClientMsgId) -> Option<i64> {
        self.lock().stored_seqs.get(&id).copied()
    }

    fn next_seq(&self) -> i64 {
        let mut recorded = self.lock();
        recorded.next_seq += 1;
        recorded.next_seq
    }

    /// Plays the server for one of the agent's sends: its local echo, then stored or
    /// refused.
    fn stored(
        &self,
        conversation: ConversationId,
        id: ClientMsgId,
        kind: MessageKind,
        body: &str,
        refusal: Option<SdkError>,
    ) {
        let mut message = self.message(conversation, self.me, kind, body);
        message.client_msg_id = id;
        message.status = MessageStatus::Pending;
        let (seq, message_id) = (message.seq, message.message_id);
        message.seq = None;
        message.message_id = None;
        self.inject(Event::MessageAdded(message.clone()));
        match refusal {
            Some(error) => self.outcome(Event::SendFailed {
                conversation_id: conversation,
                client_msg_id: id,
                kind: OutboxKind::Send,
                error,
            }),
            None => {
                message.seq = seq;
                message.message_id = message_id;
                message.status = MessageStatus::Sent;
                if let Some(message_id) = message_id {
                    self.lock().stored.insert(id, message_id);
                }
                if let Some(seq) = seq {
                    self.lock().stored_seqs.insert(id, seq);
                }
                self.outcome(Event::MessageSent(message));
            }
        }
    }

    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A server refusal with `code`, as the gateway or auth-svc sends it.
pub fn server_error(code: &str) -> SdkError {
    SdkError::Server {
        code: code.to_owned(),
        message: code.replace('_', " "),
        retryable: false,
        retry_after_s: None,
        action_id: None,
    }
}

/// Waits until `done()` holds, rechecking whenever `changed` is notified; panics after 60 s.
pub(crate) async fn wait(changed: &Notify, what: &str, done: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let notified = changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if done() {
            return;
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            panic!("timed out waiting for {what}");
        }
    }
}
