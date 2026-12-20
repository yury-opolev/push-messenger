//! What rides on a connection, kept apart from the socket so it can be tested without one
//! (spec §4, §8.3, §8.4): deliveries are stored and then acknowledged in batches, the
//! outbox is sent one row per conversation in order, receipts, read positions and contact
//! changes are applied, and each change becomes an event for the UI. The connection
//! (`connection.rs`) feeds the [`Engine`] the frames it receives and sends the frames the
//! engine asks for.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use push_domain::{CallId, ClientMsgId, ConversationId, DeviceId, UserId};
use push_proto::v1::frame::Body;
use push_proto::v1::{self, ListContacts, ListConversations, ReadUpTo, request, response};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::time::Instant;
use uuid::Uuid;

use crate::SdkError;
use crate::attachments::UploadOutcome;
use crate::calls::{CallEndReason, CallErrorCode, CallEvent, CallState, IceCandidate, SdpKind};
use crate::error::{action_id, error_code_name};
use crate::model::{Activity, ActivityState, Contact, ContactState, Event, OutboxKind, Presence};
use crate::outgoing::{AgentSettings, OutgoingAction};
use crate::policy::{Acks, Backoff};
use crate::store::{Applied, Store, bytes};

/// How many events wait for the app at most. An app that stops reading loses the newer
/// ones and is told so with [`Event::EventsLost`]; the store holds everything anyway.
pub(crate) const EVENT_QUEUE: usize = 10_000;

/// What the connection and the app's calls share: the store, the event stream, the
/// presence sharing setting this client last learned, and what it knows of calls.
pub(crate) struct Shared {
    store: Mutex<Store>,
    events: Mutex<Queue>,
    /// The user and whether they share presence, as last answered to this client; `None`
    /// (unknown) counts as sharing.
    presence_sharing: Mutex<Option<(UserId, bool)>>,
    /// Whether a connection serves, and whether calls are available on it: one of
    /// [`NOT_SERVING`], [`SERVING`] and [`SERVING_CALLS`].
    calls_offered: AtomicU8,
    pub attachment_max_bytes: AtomicU64,
    /// The calls this client knows to be live, for [`CallEvent::Synced`]'s `gone`.
    live_calls: Mutex<LiveCalls>,
}

/// No connection serves.
const NOT_SERVING: u8 = 0;
/// A connection serves, without calls (the client did not ask, or its server does not
/// offer them).
const SERVING: u8 = 1;
/// A connection serves, and calls are available on it.
const SERVING_CALLS: u8 = 2;

#[derive(Default)]
struct LiveCalls {
    live: BTreeSet<CallId>,
    /// The live calls this client invited to that were neither answered nor ended yet:
    /// a refusal of one means the server never had the call.
    unanswered: BTreeSet<CallId>,
    /// The serving connection has not had its `CallSync` yet.
    awaiting_sync: bool,
    /// The calls this client invited to or accepted on the serving connection before
    /// its first `CallSync`: the gateway lists the calls before it reads any frame of
    /// the connection, so that sync cannot name them.
    unsynced: BTreeSet<CallId>,
}

/// The sending end of the event queue.
struct Queue {
    sender: mpsc::Sender<Event>,
    /// Events were dropped and `EventsLost` is in the queue for them.
    lost: bool,
}

impl Shared {
    /// `events` is bounded ([`EVENT_QUEUE`]).
    pub fn new(store: Store, events: mpsc::Sender<Event>) -> Self {
        Self {
            store: Mutex::new(store),
            events: Mutex::new(Queue {
                sender: events,
                lost: false,
            }),
            presence_sharing: Mutex::new(None),
            calls_offered: AtomicU8::new(NOT_SERVING),
            attachment_max_bytes: AtomicU64::new(0),
            live_calls: Mutex::new(LiveCalls::default()),
        }
    }

    /// Whether calls are available on the serving connection: `None` while no
    /// connection serves, `Some(offered)` while one does.
    pub fn calls_offered(&self) -> Option<bool> {
        match self.calls_offered.load(Ordering::SeqCst) {
            NOT_SERVING => None,
            serving => Some(serving == SERVING_CALLS),
        }
    }

    /// Whether calls are available now: a connection serves and offers them.
    pub fn calls_available(&self) -> bool {
        self.calls_offered() == Some(true)
    }

    /// `Some(offered)` when a connection starts serving, `None` when it stops.
    pub fn set_calls_offered(&self, offered: Option<bool>) {
        let value = match offered {
            None => NOT_SERVING,
            Some(false) => SERVING,
            Some(true) => SERVING_CALLS,
        };
        let mut calls = self.live_calls();
        calls.awaiting_sync = offered.is_some();
        calls.unsynced.clear();
        self.calls_offered.store(value, Ordering::SeqCst);
    }

    /// Forgets what is known of calls (a sign-out, or the store changed hands): no
    /// connection serves, and no call is live.
    pub fn forget_calls(&self) {
        self.set_calls_offered(None);
        *self.live_calls() = LiveCalls::default();
    }

    fn live_calls(&self) -> MutexGuard<'_, LiveCalls> {
        self.live_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A call this client accepted is live. Whether it was not known as live before.
    pub fn call_live(&self, call: CallId) -> bool {
        let mut calls = self.live_calls();
        if calls.awaiting_sync {
            calls.unsynced.insert(call);
        }
        calls.live.insert(call)
    }

    /// A call this client invited to is live, until the server refuses the invite.
    pub fn call_invited(&self, call: CallId) {
        let mut calls = self.live_calls();
        if calls.awaiting_sync {
            calls.unsynced.insert(call);
        }
        calls.live.insert(call);
        calls.unanswered.insert(call);
    }

    /// The frame that made `call` live was not sent after all.
    pub fn call_unsent(&self, call: CallId) {
        let mut calls = self.live_calls();
        calls.unsynced.remove(&call);
        calls.live.remove(&call);
        calls.unanswered.remove(&call);
    }

    /// A call this client heard of is live.
    fn call_heard(&self, call: CallId) {
        self.live_calls().live.insert(call);
    }

    /// The call was answered: it exists for the server.
    fn call_answered(&self, call: CallId) {
        let mut calls = self.live_calls();
        calls.live.insert(call);
        calls.unanswered.remove(&call);
    }

    fn call_over(&self, call: CallId) {
        let mut calls = self.live_calls();
        calls.live.remove(&call);
        calls.unanswered.remove(&call);
    }

    /// The server refused a frame of `call` with `code`: an invite refused with a code
    /// only an invite can get was never a call. Any other refusal (of a buffered
    /// `CallIce`, say) leaves the call as it was.
    fn call_refused(&self, call: CallId, code: CallErrorCode) {
        if !matches!(
            code,
            CallErrorCode::InCall
                | CallErrorCode::NotContact
                | CallErrorCode::RateLimited
                | CallErrorCode::WaitingForOwner
                | CallErrorCode::NotAllowedByOwner
        ) {
            return;
        }
        let mut calls = self.live_calls();
        if calls.unanswered.remove(&call) {
            calls.live.remove(&call);
            calls.unsynced.remove(&call);
        }
    }

    /// The server listed the user's calls (`listed`, every id it named, readable entry
    /// or not): they are the live ones now, with those made on this connection before
    /// its first sync. The calls known as live before that are not, in id order.
    fn calls_synced(&self, listed: BTreeSet<CallId>) -> Vec<CallId> {
        let mut calls = self.live_calls();
        calls.awaiting_sync = false;
        let unsynced = std::mem::take(&mut calls.unsynced);
        let previous = std::mem::replace(&mut calls.live, listed);
        let kept: Vec<CallId> = unsynced.intersection(&previous).copied().collect();
        calls.live.extend(kept);
        // Listed, an invite exists; not listed, it is gone (unless the sync could not
        // name it).
        let live = calls.live.clone();
        calls
            .unanswered
            .retain(|call| unsynced.contains(call) && live.contains(call));
        previous.difference(&calls.live).copied().collect()
    }

    /// Records the presence sharing setting of `user` that the server answered.
    pub fn learned_presence_sharing(&self, user: UserId, share: bool) {
        *self
            .presence_sharing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((user, share));
    }

    /// Whether a presence change of `about` is dropped: the signed-in user is known to
    /// hide their presence, and `about` is someone else. The opt-out is reciprocal, but an
    /// announcement the server computed just before the hide committed can still arrive.
    fn drops_presence_of(&self, about: UserId) -> bool {
        let learned = *self
            .presence_sharing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match learned {
            Some((hider, false)) if hider != about => {
                // A setting learned for another user (signed out since) does not count.
                self.store().owner().ok().flatten() == Some(hider)
            }
            _ => false,
        }
    }

    /// The store. Each use is short: one statement or one transaction.
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Tells the UI. An app that dropped its event stream is not told. When only one
    /// place is left in the queue, events are dropped and the last place takes one
    /// `EventsLost`, which tells the app to reload from the store once it reads again.
    pub fn emit(&self, event: Event) {
        let mut queue = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.sender.capacity() > 1 {
            queue.lost = false;
            let _ = queue.sender.try_send(event);
        } else if !queue.lost {
            queue.lost = true;
            if let Err(TrySendError::Full(_)) = queue.sender.try_send(Event::EventsLost) {
                tracing::warn!("the event queue is full");
            }
        }
    }
}

/// How long before its uploads expire a message is no longer sent with them: they are
/// uploaded again (allowing for the server's clock).
const UPLOAD_MARGIN_MS: i64 = 10 * 60 * 1000;

/// Legacy INVALID diagnostics for expired or collected uploads. Ownership and reuse
/// refusals are final; only these reasons call for uploading again.
const UPLOAD_REFUSALS: [&str; 3] = [
    "unknown attachment",
    "expired",
    "expired or unknown attachment",
];

/// The error of a message with images where attachments are not available: the app did
/// not opt in ([`crate::Config::attachments`]), or the server does not offer them.
pub(crate) fn attachments_not_available() -> SdkError {
    SdkError::Server {
        code: "not_available".to_owned(),
        message: "attachments are not available on this connection".to_owned(),
        retryable: false,
        retry_after_s: None,
        action_id: None,
    }
}

/// Most outbox rows one wake sends: the rest follow as `SendAck`s come back, so a full
/// outbox never holds the connection in the frame budget for long.
const MAX_SENDS_AT_ONCE: usize = 20;

/// Most `ReadUpTo` frames one wake produces, and most `Ack`s one flush produces: the rest
/// go on later turns of the connection, so reads of the socket (a `Pong` among them) are
/// never held back by a long run of frames waiting for the frame budget.
pub(crate) const MAX_FRAMES_PER_TURN: usize = 20;

/// The engine's own requests have ids from here up; the app's count up from 1.
pub(crate) const INTERNAL_REQUESTS: u64 = 1 << 63;

/// One of the engine's own requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Internal {
    Conversations,
    Contacts,
}

pub(crate) struct Engine {
    shared: Arc<Shared>,
    acks: Acks,
    /// Read positions sent as `ReadUpTo` on this connection.
    reads_sent: HashMap<ConversationId, i64>,
    next_internal: u64,
    internal: HashMap<u64, Internal>,
    /// Another conversation listing is wanted once the one in flight is answered.
    relist: bool,
    /// A delivery could not be stored: the connection must end (see `on_deliver`).
    broken: bool,
    /// The last wake left read positions unsent: it is wanted again.
    backlog: bool,
    /// Whether the connection serves attachments (both sides list the capability).
    attachments: bool,
    /// Outbox rows whose images must be uploaded now (see [`Engine::take_uploads`]).
    uploads: Vec<ClientMsgId>,
    /// Failed upload attempts in a row, per outbox row: the backoff.
    upload_failures: HashMap<ClientMsgId, u32>,
    /// Outbox rows whose uploads were refused by a send and uploaded again: once only.
    reuploaded: BTreeSet<ClientMsgId>,
}

impl Engine {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            acks: Acks::default(),
            reads_sent: HashMap::new(),
            next_internal: INTERNAL_REQUESTS,
            internal: HashMap::new(),
            relist: false,
            broken: false,
            backlog: false,
            attachments: false,
            uploads: Vec::new(),
            upload_failures: HashMap::new(),
            reuploaded: BTreeSet::new(),
        }
    }

    /// Whether the connection about to start serves attachments; set before
    /// [`Engine::start`].
    pub fn set_attachments(&mut self, available: bool) {
        self.attachments = available;
    }

    /// The outbox rows whose images to upload now, each once: the connection uploads them
    /// and reports with [`Engine::on_uploaded`].
    pub fn take_uploads(&mut self) -> Vec<ClientMsgId> {
        std::mem::take(&mut self.uploads)
    }

    /// The images of outbox row `id` were uploaded, or could not be.
    pub fn on_uploaded(
        &mut self,
        id: ClientMsgId,
        outcome: UploadOutcome,
        now_ms: i64,
        out: &mut Vec<Body>,
    ) {
        match outcome {
            UploadOutcome::Done => {
                self.upload_failures.remove(&id);
                if let Err(error) = self.shared.store().retry_at(id, now_ms) {
                    tracing::warn!(code = error.code(), "could not queue an uploaded message");
                }
            }
            UploadOutcome::Retry { retry_after_s } => {
                let failures = self.upload_failures.entry(id).or_insert(0);
                let delay = match retry_after_s {
                    Some(seconds) => Duration::from_secs(u64::from(seconds)),
                    None => Backoff::OUTBOX.delay(*failures),
                };
                *failures = failures.saturating_add(1);
                let at = now_ms + i64::try_from(delay.as_millis()).unwrap_or(i64::MAX / 2);
                if let Err(error) = self.shared.store().retry_at(id, at) {
                    tracing::warn!(code = error.code(), "could not schedule an upload");
                }
            }
            UploadOutcome::Failed(error) => self.give_up(id, &error),
        }
        self.pump(now_ms, out);
    }

    /// Outbox row `id` cannot be sent: it leaves the outbox (with whatever depended on
    /// it) and the UI is told.
    fn give_up(&mut self, id: ClientMsgId, error: &SdkError) {
        self.forget_uploads(id);
        let removed = self.shared.store().refused(id);
        match removed {
            Ok(removed) => {
                for row in removed {
                    self.shared.emit(Event::SendFailed {
                        conversation_id: row.conversation_id,
                        client_msg_id: row.client_msg_id,
                        kind: row.kind,
                        error: error.clone(),
                    });
                }
            }
            Err(error) => tracing::warn!(code = error.code(), "could not record a failed send"),
        }
    }

    fn forget_uploads(&mut self, id: ClientMsgId) {
        self.upload_failures.remove(&id);
        self.reuploaded.remove(&id);
    }

    /// A wake left read positions unsent; call [`Engine::wake`] again once the frames it
    /// produced are out.
    pub fn backlog(&self) -> bool {
        self.backlog
    }

    /// A delivery could not be stored: end the connection and reconnect with backoff.
    pub fn broken(&self) -> bool {
        self.broken
    }

    /// A connection is `Ready`: list conversations and contacts (spec §4.5, to catch up on
    /// receipts and changes missed while away), send unconfirmed read positions, and
    /// start the outbox. Rows left in flight by the previous connection go again with
    /// the same `client_msg_id`.
    pub fn start(&mut self, now_ms: i64, out: &mut Vec<Body>) {
        self.stop();
        self.ask(Internal::Conversations, out);
        self.ask(Internal::Contacts, out);
        self.wake(now_ms, out);
    }

    /// The connection ended.
    pub fn stop(&mut self) {
        if let Err(error) = self.shared.store().requeue_in_flight() {
            tracing::warn!(code = error.code(), "could not requeue the outbox");
        }
        self.acks.clear();
        self.reads_sent.clear();
        self.internal.clear();
        self.relist = false;
        self.broken = false;
        self.backlog = false;
        self.uploads.clear();
    }

    /// The app queued something or marked something read.
    pub fn wake(&mut self, now_ms: i64, out: &mut Vec<Body>) {
        self.backlog = false;
        let reads = self.shared.store().unsynced_reads();
        match reads {
            Ok(reads) => {
                let mut produced = 0;
                for (conversation, seq) in reads {
                    if self
                        .reads_sent
                        .get(&conversation)
                        .is_some_and(|sent| *sent >= seq)
                    {
                        continue;
                    }
                    if produced == MAX_FRAMES_PER_TURN {
                        self.backlog = true;
                        break;
                    }
                    produced += 1;
                    self.reads_sent.insert(conversation, seq);
                    out.push(Body::ReadUpTo(ReadUpTo {
                        conversation_id: bytes(conversation.0),
                        seq,
                    }));
                }
            }
            Err(error) => tracing::warn!(code = error.code(), "could not read the read positions"),
        }
        self.pump(now_ms, out);
    }

    /// Sends the outbox rows that are due: the first of each conversation, one in flight
    /// at a time (spec §4.2, §8.4). A message whose images are not all uploaded (or whose
    /// uploads expire soon) waits for its uploads instead, holding its conversation back.
    fn pump(&mut self, now_ms: i64, out: &mut Vec<Body>) {
        let mut unavailable = Vec::new();
        {
            let mut store = self.shared.store();
            let due = match store.due(now_ms) {
                Ok(due) => due,
                Err(error) => {
                    tracing::warn!(code = error.code(), "could not read the outbox");
                    return;
                }
            };
            for row in due.into_iter().take(MAX_SENDS_AT_ONCE) {
                let id = row.client_msg_id;
                let images = if row.kind == OutboxKind::Send {
                    match store.outbox_images(id) {
                        Ok(images) => images,
                        Err(error) => {
                            tracing::warn!(code = error.code(), "could not read the outbox");
                            return;
                        }
                    }
                } else {
                    Vec::new()
                };
                let fresh_until = now_ms.saturating_add(UPLOAD_MARGIN_MS).saturating_mul(1000);
                let uploads: Option<Vec<_>> = images
                    .iter()
                    .map(|image| image.upload.filter(|(_, expires)| *expires > fresh_until))
                    .map(|upload| upload.map(|(upload, _)| upload))
                    .collect();
                let marked = match uploads {
                    _ if !images.is_empty() && !self.attachments => {
                        unavailable.push(id);
                        continue;
                    }
                    Some(uploads) => store.mark_in_flight(id).map(|()| row.frame_with(&uploads)),
                    None => {
                        // Uploads about to expire are not worth sending: upload again.
                        let stale = images.iter().any(|image| {
                            image
                                .upload
                                .is_some_and(|(_, expires)| expires <= fresh_until)
                        });
                        let cleared = if stale {
                            store.clear_uploads(id)
                        } else {
                            Ok(())
                        };
                        if let Err(error) = cleared.and_then(|()| store.mark_uploading(id)) {
                            tracing::warn!(code = error.code(), "could not mark an outbox row");
                            return;
                        }
                        self.uploads.push(id);
                        continue;
                    }
                };
                match marked {
                    Ok(frame) => out.push(frame),
                    Err(error) => {
                        tracing::warn!(code = error.code(), "could not mark an outbox row");
                        return;
                    }
                }
            }
        }
        if !unavailable.is_empty() {
            let error = attachments_not_available();
            for id in unavailable {
                self.give_up(id, &error);
            }
            // The next rows of those conversations are due now.
            self.pump(now_ms, out);
        }
    }

    /// When the next outbox row waiting for a retry is due, in milliseconds since the
    /// Unix epoch, if it is later than `now_ms`.
    pub fn retry_due(&self, now_ms: i64) -> Option<i64> {
        self.shared
            .store()
            .next_due()
            .ok()
            .flatten()
            .filter(|due| *due > now_ms)
    }

    /// When the waiting acknowledgements are due.
    pub fn acks_due(&self) -> Option<Instant> {
        self.acks.due_at()
    }

    /// One `Ack` per conversation, naming the highest `seq` stored, at most
    /// [`MAX_FRAMES_PER_TURN`] of them; the rest stay due.
    pub fn flush_acks(&mut self, out: &mut Vec<Body>) {
        for (conversation, seq) in self.acks.take_up_to(MAX_FRAMES_PER_TURN) {
            out.push(Body::Ack(v1::Ack {
                conversation_id: bytes(conversation.0),
                seq,
            }));
        }
    }

    fn ask(&mut self, what: Internal, out: &mut Vec<Body>) {
        let request_id = self.next_internal;
        self.next_internal += 1;
        self.internal.insert(request_id, what);
        let body = match what {
            // Hidden ones too: the store keeps the flag, and the app decides.
            Internal::Conversations => request::Body::ListConversations(ListConversations {
                changed_since: None,
                include_hidden: true,
            }),
            Internal::Contacts => request::Body::ListContacts(ListContacts {}),
        };
        out.push(Body::Request(v1::Request {
            request_id,
            body: Some(body),
        }));
    }

    /// Lists the conversations again, once the listing in flight is answered.
    fn relist(&mut self, out: &mut Vec<Body>) {
        if self
            .internal
            .values()
            .any(|what| *what == Internal::Conversations)
        {
            self.relist = true;
        } else {
            self.ask(Internal::Conversations, out);
        }
    }

    /// Handles a frame from the gateway. Frames that are the connection's business
    /// (answers to the app's requests, `AuthExpiring`, `Pong`, errors that name no outbox
    /// row) are handed back.
    pub fn on_frame(
        &mut self,
        body: Body,
        now: Instant,
        now_ms: i64,
        out: &mut Vec<Body>,
    ) -> Option<Body> {
        match body {
            Body::Deliver(entry) => self.on_deliver(&entry, now, out),
            Body::SendAck(ack) => self.on_send_ack(&ack, now_ms, out),
            Body::Error(error) if error.client_msg_id.is_some() => {
                self.on_send_error(&error, now_ms, out);
            }
            Body::Error(error)
                if error
                    .request_id
                    .is_some_and(|id| self.internal.contains_key(&id)) =>
            {
                let what = error.request_id.and_then(|id| self.internal.remove(&id));
                tracing::info!(?what, code = ?error.code(), "a listing failed; the next connection lists again");
            }
            Body::Response(answer) if self.internal.contains_key(&answer.request_id) => {
                let what = self.internal.remove(&answer.request_id);
                self.on_listing(what, answer.body, out);
            }
            Body::Receipt(receipt) => self.on_receipt(&receipt),
            Body::ReadPosition(position) => self.on_read_position(&position),
            Body::ContactEvent(event) => self.on_contact_event(&event, out),
            Body::ActivityEvent(event) => self.on_activity_event(&event, now_ms),
            Body::PresenceEvent(event) => self.on_presence_event(&event),
            Body::ConversationFlags(flags) => self.on_conversation_flags(&flags, out),
            Body::AgentContactEvent(event) => self.on_agent_contact(&event),
            Body::AgentSettingsEvent(event) => self.on_agent_settings(&event),
            Body::OutgoingActionEvent(event) => self.on_outgoing_action(&event),
            Body::CallIncoming(_)
            | Body::CallAccepted(_)
            | Body::CallTaken(_)
            | Body::CallEnded(_)
            | Body::CallError(_)
            | Body::CallSync(_)
            | Body::PeerCallIce(_)
            | Body::PeerCallRenegotiate(_)
            | Body::CallHistoryChanged(_) => match self.on_call_frame(body, now_ms) {
                Some(event) => self.shared.emit(Event::Call(event)),
                None => tracing::debug!("dropped a call frame with an unreadable id or kind"),
            },
            other => return Some(other),
        }
        None
    }

    fn on_deliver(&mut self, entry: &v1::Deliver, now: Instant, out: &mut Vec<Body>) {
        let Ok(conversation) = Uuid::from_slice(&entry.conversation_id).map(ConversationId) else {
            tracing::warn!("a delivery names no conversation");
            return;
        };
        let result = {
            let mut store = self.shared.store();
            store.apply_deliver(entry).and_then(|applied| {
                let card = match &applied.0 {
                    Applied::Added(message) | Applied::Confirmed(message) => {
                        store.mark_answered(message)?
                    }
                    _ => None,
                };
                Ok((applied, card, store.received(conversation)?))
            })
        };
        let ((applied, changed, created), card, received) = match result {
            Ok(result) => result,
            // An entry with ids that are not ids can never be stored: skipped.
            Err(error @ SdkError::Network(_)) => {
                tracing::warn!(code = error.code(), "skipped a malformed delivery");
                return;
            }
            Err(error) => {
                // Not acknowledged, and nothing after it may be on this connection: the
                // gateway does not send an entry twice on one connection, and the next
                // Ack, naming a higher seq, would cover this one for good. The connection
                // ends; the next one syncs again from the last Ack.
                tracing::warn!(
                    code = error.code(),
                    "could not store a delivery: reconnecting"
                );
                self.broken = true;
                return;
            }
        };
        match applied {
            Applied::Added(message) => self.shared.emit(Event::MessageAdded(message)),
            Applied::Confirmed(message) => self.shared.emit(Event::MessageSent(message)),
            Applied::Edited(message) => self.shared.emit(Event::MessageEdited(message)),
            Applied::Deleted(message) => self.shared.emit(Event::MessageDeleted(message)),
            Applied::Duplicate | Applied::Skipped => {}
        }
        // The answer closed its card: the card shows as answered now.
        if let Some(card) = card {
            self.shared.emit(Event::MessageEdited(card));
        }
        if let Some(conversation) = changed {
            self.shared.emit(Event::ConversationChanged(conversation));
        }
        if created {
            // Its kind and peer come with the listing.
            self.relist(out);
        }
        // A replay is acknowledged again: the last ack may have been lost.
        self.acks.stored(conversation, received, now);
    }

    fn on_send_ack(&mut self, ack: &v1::SendAck, now_ms: i64, out: &mut Vec<Body>) {
        let acknowledged = self.shared.store().acknowledged(ack);
        let row = match acknowledged {
            Ok(Some(row)) => row,
            // Acknowledged before, on an earlier attempt.
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(code = error.code(), "could not record a SendAck");
                return;
            }
        };
        self.forget_uploads(row.client_msg_id);
        let events = {
            let mut store = self.shared.store();
            match (row.kind, row.target_client_msg_id) {
                (OutboxKind::Send, _) => store
                    .message(row.conversation_id, row.client_msg_id)
                    .and_then(|message| {
                        let Some(message) = message else {
                            return Ok(Vec::new());
                        };
                        // A stored answer is the card's first valid one: it closes the card.
                        let card = store.mark_answered(&message)?;
                        Ok(std::iter::once(Event::MessageSent(message))
                            .chain(card.map(Event::MessageEdited))
                            .collect())
                    }),
                (OutboxKind::Edit, Some(target)) => store
                    .edit(
                        row.conversation_id,
                        target,
                        row.body.as_deref().unwrap_or_default().as_bytes(),
                        ack.server_ts,
                        ack.seq,
                    )
                    .map(|applied| match applied {
                        Applied::Edited(message) => vec![Event::MessageEdited(message)],
                        _ => Vec::new(),
                    }),
                (OutboxKind::Delete, Some(target)) => store
                    .erase(row.conversation_id, target, ack.seq)
                    .map(|applied| match applied {
                        Applied::Deleted(message) => vec![Event::MessageDeleted(message)],
                        _ => Vec::new(),
                    }),
                (_, None) => Ok(Vec::new()),
            }
        };
        match events {
            Ok(events) => {
                for event in events {
                    self.shared.emit(event);
                }
            }
            Err(error) => tracing::warn!(code = error.code(), "could not apply a SendAck"),
        }
        self.pump(now_ms, out);
    }

    /// A send, edit or delete failed: retried later if the server says it may succeed,
    /// else it leaves the outbox (with whatever depended on it) and the UI is told.
    fn on_send_error(&mut self, error: &v1::Error, now_ms: i64, out: &mut Vec<Body>) {
        let Some(id) = error
            .client_msg_id
            .as_deref()
            .and_then(|id| Uuid::from_slice(id).ok())
            .map(ClientMsgId)
        else {
            return;
        };
        if self.reupload(id, error, now_ms) {
            self.pump(now_ms, out);
            return;
        }
        let outcome = {
            let mut store = self.shared.store();
            match store.outbox_row(id) {
                Ok(Some(row)) if error.retryable => {
                    let delay_ms = match error.retry_after_s {
                        Some(seconds) => i64::from(seconds) * 1000,
                        None => {
                            let delay = Backoff::OUTBOX.delay(row.attempts.saturating_sub(1));
                            i64::try_from(delay.as_millis()).unwrap_or(i64::MAX)
                        }
                    };
                    store.retry_at(id, now_ms + delay_ms).map(|()| Vec::new())
                }
                Ok(Some(_)) => {
                    drop(store);
                    self.forget_uploads(id);
                    self.shared.store().refused(id)
                }
                Ok(None) => Ok(Vec::new()),
                Err(error) => Err(error),
            }
        };
        match outcome {
            Ok(removed) => {
                for row in removed {
                    self.shared.emit(Event::SendFailed {
                        conversation_id: row.conversation_id,
                        client_msg_id: row.client_msg_id,
                        kind: row.kind,
                        error: SdkError::from_frame(error),
                    });
                }
            }
            Err(error) => tracing::warn!(code = error.code(), "could not record a failed send"),
        }
        self.pump(now_ms, out);
    }

    /// A send refused because its uploads are gone (expired or collected):
    /// the images are uploaded again and the message sent with the same `client_msg_id`,
    /// once. Whether it was.
    fn reupload(&mut self, id: ClientMsgId, error: &v1::Error, now_ms: i64) -> bool {
        let legacy_reason = error
            .message
            .strip_prefix("invalid input: ")
            .unwrap_or(&error.message);
        let refused_uploads = error.code() == v1::ErrorCode::AttachmentExpired
            || (error.code() == v1::ErrorCode::Invalid && UPLOAD_REFUSALS.contains(&legacy_reason));
        if !refused_uploads || self.reuploaded.contains(&id) {
            return false;
        }
        let mut store = self.shared.store();
        let has_images = store
            .outbox_images(id)
            .is_ok_and(|images| !images.is_empty());
        if !has_images {
            return false;
        }
        match store
            .clear_uploads(id)
            .and_then(|()| store.retry_at(id, now_ms))
        {
            Ok(()) => {
                drop(store);
                tracing::info!(reason = error.message, "uploading a message's images again");
                self.reuploaded.insert(id);
                true
            }
            Err(failure) => {
                tracing::warn!(code = failure.code(), "could not upload images again");
                false
            }
        }
    }

    fn on_listing(
        &mut self,
        what: Option<Internal>,
        answer: Option<response::Body>,
        out: &mut Vec<Body>,
    ) {
        match (what, answer) {
            (Some(Internal::Conversations), Some(response::Body::Conversations(list))) => {
                for summary in &list.conversations {
                    let applied = self.shared.store().apply_summary(summary);
                    match applied {
                        Ok(Some(conversation)) => {
                            self.shared.emit(Event::ConversationChanged(conversation));
                        }
                        Ok(None) => {}
                        Err(error) => {
                            tracing::warn!(code = error.code(), "could not store a listing");
                        }
                    }
                }
                if std::mem::take(&mut self.relist) {
                    self.ask(Internal::Conversations, out);
                }
            }
            (Some(Internal::Contacts), Some(response::Body::Contacts(list))) => {
                let listed: Vec<Contact> = list
                    .contacts
                    .iter()
                    .filter_map(|contact| {
                        Some(Contact {
                            user_id: Uuid::from_slice(&contact.user_id).ok()?.into(),
                            state: ContactState::from_wire(contact.state()),
                        })
                    })
                    .collect();
                let replaced = self.shared.store().replace_contacts(&listed);
                match replaced {
                    Ok(changed) => {
                        for contact in changed {
                            self.shared.emit(Event::ContactChanged(contact));
                        }
                    }
                    Err(error) => tracing::warn!(code = error.code(), "could not store contacts"),
                }
            }
            _ => tracing::warn!("a listing was answered with something else"),
        }
    }

    /// Receipts can arrive in any order: the store keeps the highest positions, and
    /// only a move is reported.
    fn on_receipt(&mut self, receipt: &v1::Receipt) {
        let Ok(conversation) = Uuid::from_slice(&receipt.conversation_id).map(ConversationId)
        else {
            return;
        };
        let (delivered, read) = match &receipt.positions {
            Some(v1::receipt::Positions::Direct(direct)) => (direct.delivered_seq, direct.read_seq),
            Some(v1::receipt::Positions::Group(group)) => {
                (group.all_delivered_seq, group.all_read_seq)
            }
            None => return,
        };
        let applied = self
            .shared
            .store()
            .apply_receipt(conversation, delivered, read);
        match applied {
            Ok(Some(moved)) => self.shared.emit(Event::ReceiptChanged {
                conversation_id: moved.id,
                peer_delivered_seq: moved.peer_delivered_seq,
                peer_read_seq: moved.peer_read_seq,
            }),
            Ok(None) => {}
            Err(error) => tracing::warn!(code = error.code(), "could not store a receipt"),
        }
    }

    fn on_read_position(&mut self, position: &v1::ReadPosition) {
        let Ok(conversation) = Uuid::from_slice(&position.conversation_id).map(ConversationId)
        else {
            return;
        };
        let applied = self
            .shared
            .store()
            .apply_read_position(conversation, position.read_seq);
        match applied {
            Ok(Some(changed)) => self.shared.emit(Event::ConversationChanged(changed)),
            Ok(None) => {}
            Err(error) => tracing::warn!(code = error.code(), "could not store a read position"),
        }
    }

    /// A relationship changed. Block and unblock hide and show conversations without
    /// changing them, so the conversations are listed again (spec §4.5).
    fn on_contact_event(&mut self, event: &v1::ContactEvent, out: &mut Vec<Body>) {
        let Ok(user) = Uuid::from_slice(&event.user_id) else {
            return;
        };
        let contact = Contact {
            user_id: user.into(),
            state: ContactState::from_wire(event.state()),
        };
        let changed = self.shared.store().set_contact(contact);
        match changed {
            Ok(true) => self.shared.emit(Event::ContactChanged(contact)),
            Ok(false) => {}
            Err(error) => tracing::warn!(code = error.code(), "could not store a contact"),
        }
        self.relist(out);
    }

    /// The user hid or unhid a conversation (here or on another device), a message showed
    /// it again, or its peer was deleted. A conversation not stored yet comes with a listing.
    fn on_conversation_flags(&mut self, flags: &v1::ConversationFlags, out: &mut Vec<Body>) {
        let Ok(conversation) = Uuid::from_slice(&flags.conversation_id).map(ConversationId) else {
            return;
        };
        let applied = {
            let mut store = self.shared.store();
            store.conversation(conversation).and_then(|known| {
                Ok(match known {
                    Some(_) => {
                        Some(store.apply_flags(conversation, flags.hidden, flags.peer_deleted)?)
                    }
                    None => None,
                })
            })
        };
        match applied {
            Ok(Some(Some(changed))) => self.shared.emit(Event::ConversationChanged(changed)),
            Ok(Some(None)) => {}
            Ok(None) => self.relist(out),
            Err(error) => tracing::warn!(code = error.code(), "could not store conversation flags"),
        }
    }

    /// One of the user's agents' relationships changed: a waiting request, or another
    /// change. Reported, not stored.
    fn on_agent_contact(&self, event: &v1::AgentContactEvent) {
        let (Ok(agent), Ok(user)) = (
            Uuid::from_slice(&event.agent_user_id),
            Uuid::from_slice(&event.user_id),
        ) else {
            return;
        };
        let (agent, user) = (UserId(agent), UserId(user));
        self.shared
            .emit(match ContactState::from_wire(event.state()) {
                ContactState::RequestedIn => Event::AgentRequestWaiting {
                    agent,
                    requester: user,
                },
                state => Event::AgentContactChanged { agent, user, state },
            });
    }

    /// The agent's owner changed its settings. Reported, not stored.
    fn on_agent_settings(&self, event: &v1::AgentSettingsEvent) {
        match event.settings.as_ref().and_then(AgentSettings::from_wire) {
            Some(settings) => self.shared.emit(Event::AgentSettingsChanged(settings)),
            None => tracing::debug!("dropped agent settings with a missing policy"),
        }
    }

    /// One of an agent's actions started waiting (to the owner) or was resolved (to the
    /// owner and the agent). Reported, not stored.
    fn on_outgoing_action(&self, event: &v1::OutgoingActionEvent) {
        match event.action.as_ref().and_then(OutgoingAction::from_wire) {
            Some(action) => self.shared.emit(Event::OutgoingActionChanged(action)),
            None => tracing::debug!("dropped an outgoing action with an unreadable id or kind"),
        }
    }

    /// Activity is reported, not stored: it expires `ttl_ms` after it arrived, on this
    /// device's clock.
    fn on_activity_event(&mut self, event: &v1::ActivityEvent, now_ms: i64) {
        let (Ok(conversation), Ok(user)) = (
            Uuid::from_slice(&event.conversation_id),
            Uuid::from_slice(&event.user_id),
        ) else {
            return;
        };
        let Some(state) = ActivityState::from_wire(event.state()) else {
            return;
        };
        self.shared.emit(Event::ActivityChanged(Activity {
            conversation_id: ConversationId(conversation),
            user_id: user.into(),
            state,
            label: event.label.clone(),
            expires_at_ms: now_ms.saturating_add(i64::from(event.ttl_ms)),
        }));
    }

    fn on_presence_event(&mut self, event: &v1::PresenceEvent) {
        if let Some(presence) = event.presence.as_ref().and_then(Presence::from_wire)
            && !self.shared.drops_presence_of(presence.user_id)
        {
            self.shared.emit(Event::PresenceChanged(presence));
        }
    }

    /// A call frame from the server, as the event for the app, keeping track of the live
    /// calls; `None` when it names no call (or user, device, SDP kind) this client can
    /// read. Server times are microseconds; ringing is timed on this device's clock.
    fn on_call_frame(&mut self, body: Body, now_ms: i64) -> Option<CallEvent> {
        let call = |id: &[u8]| Uuid::from_slice(id).ok().map(CallId);
        let event = match body {
            Body::CallIncoming(incoming) => CallEvent::Incoming {
                call_id: call(&incoming.call_id)?,
                caller_id: UserId(Uuid::from_slice(&incoming.caller_user_id).ok()?),
                offer_sdp: incoming.offer_sdp,
                expires_at_ms: now_ms.saturating_add(i64::from(incoming.expires_in_ms)),
            },
            Body::CallAccepted(accepted) => CallEvent::Accepted {
                call_id: call(&accepted.call_id)?,
                answer_sdp: accepted.answer_sdp,
                answered_device_id: DeviceId(Uuid::from_slice(&accepted.answered_device_id).ok()?),
            },
            Body::CallTaken(taken) => CallEvent::Taken {
                call_id: call(&taken.call_id)?,
            },
            Body::CallEnded(ended) => CallEvent::Ended {
                call_id: call(&ended.call_id)?,
                reason: CallEndReason::from_wire(ended.reason()),
                duration_s: ended.duration_s,
            },
            Body::CallError(error) => CallEvent::Error {
                call_id: call(&error.call_id)?,
                code: CallErrorCode::from_wire(error.code()),
                error: SdkError::Server {
                    code: error_code_name(error.code()),
                    message: error.message,
                    retryable: error.retryable,
                    retry_after_s: error.retry_after_s,
                    action_id: action_id(error.action_id.as_deref()),
                },
            },
            Body::CallSync(sync) => {
                let listed = sync
                    .calls
                    .iter()
                    .filter_map(|state| call(&state.call_id))
                    .collect();
                let calls: Vec<CallState> = sync
                    .calls
                    .into_iter()
                    .filter_map(|state| CallState::from_wire(state, now_ms))
                    .collect();
                let gone = self.shared.calls_synced(listed);
                return Some(CallEvent::Synced { calls, gone });
            }
            Body::PeerCallIce(ice) => CallEvent::PeerIce {
                call_id: call(&ice.call_id)?,
                candidate: IceCandidate::from_wire(ice),
            },
            Body::PeerCallRenegotiate(renegotiate) => CallEvent::PeerRenegotiate {
                call_id: call(&renegotiate.call_id)?,
                kind: SdpKind::from_wire(renegotiate.r#type())?,
                sdp: renegotiate.sdp,
            },
            Body::CallHistoryChanged(changed) => CallEvent::HistoryChanged {
                latest_ended_at_ms: changed
                    .latest_ended_at
                    .map(|micros| micros.div_euclid(1_000)),
            },
            _ => return None,
        };
        match &event {
            CallEvent::Incoming { call_id, .. } => self.shared.call_heard(*call_id),
            CallEvent::Accepted { call_id, .. } => self.shared.call_answered(*call_id),
            CallEvent::Taken { call_id }
            | CallEvent::Ended { call_id, .. }
            | CallEvent::Error {
                call_id,
                code: CallErrorCode::CallNotFound,
                ..
            } => self.shared.call_over(*call_id),
            CallEvent::Error { call_id, code, .. } => self.shared.call_refused(*call_id, *code),
            _ => {}
        }
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use push_domain::{MessageId, UserId};
    use push_proto::v1::{EntryKind, ErrorCode};

    use super::*;
    use crate::calls::{CallDirection, CallStatus};
    use crate::model::{ConversationKind, MessageKind, MessageStatus, PresenceState};
    use crate::store::tests::{answer_entry, card_entry, entry};

    struct Fixture {
        engine: Engine,
        shared: Arc<Shared>,
        events: mpsc::Receiver<Event>,
        me: UserId,
        peer: UserId,
        conversation: ConversationId,
    }

    fn fixture() -> Fixture {
        let mut store = Store::open(":memory:", None).unwrap();
        let (me, peer) = (UserId::new(), UserId::new());
        store.bind_owner(me).unwrap();
        let conversation = ConversationId::new();
        store.open_direct(conversation, peer).unwrap();
        let (sender, events) = mpsc::channel(EVENT_QUEUE);
        let shared = Arc::new(Shared::new(store, sender));
        Fixture {
            engine: Engine::new(shared.clone()),
            shared,
            events,
            me,
            peer,
            conversation,
        }
    }

    impl Fixture {
        fn events(&mut self) -> Vec<Event> {
            let mut events = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                events.push(event);
            }
            events
        }

        fn frame(&mut self, body: Body) -> (Option<Body>, Vec<Body>) {
            let mut out = Vec::new();
            let back = self.engine.on_frame(body, Instant::now(), 0, &mut out);
            (back, out)
        }

        fn queue(&self, text: &str) -> ClientMsgId {
            let id = ClientMsgId::new();
            self.shared
                .store()
                .queue_send(self.conversation, id, text, 1)
                .unwrap();
            id
        }
    }

    fn sends(out: &[Body]) -> Vec<Vec<u8>> {
        out.iter()
            .filter_map(|body| match body {
                Body::Send(send) => Some(send.client_msg_id.clone()),
                Body::Edit(edit) => Some(edit.client_msg_id.clone()),
                _ => None,
            })
            .collect()
    }

    fn send_ack(id: ClientMsgId, seq: i64) -> Body {
        Body::SendAck(v1::SendAck {
            client_msg_id: bytes(id.0),
            message_id: bytes(MessageId::new().0),
            seq,
            server_ts: 100 + seq,
        })
    }

    #[test]
    fn a_connection_lists_and_sends_one_row_per_conversation() {
        let mut f = fixture();
        let (a, _b) = (f.queue("a"), f.queue("b"));
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        let requests: Vec<_> = out
            .iter()
            .filter_map(|body| match body {
                Body::Request(request) => Some(request.request_id >= INTERNAL_REQUESTS),
                _ => None,
            })
            .collect();
        assert_eq!(
            requests,
            [true, true],
            "conversations and contacts are listed"
        );
        assert_eq!(sends(&out), [bytes(a.0)], "b waits for a");

        let (_, out) = f.frame(send_ack(a, 1));
        assert_eq!(sends(&out), [bytes(_b.0)]);
        let events = f.events();
        assert!(matches!(&events[..], [Event::MessageSent(message)]
            if message.seq == Some(1) && message.status == MessageStatus::Sent));
    }

    #[test]
    fn a_full_outbox_is_sent_twenty_rows_at_a_time() {
        let mut f = fixture();
        let mut first = Vec::new();
        for _ in 0..25 {
            let conversation = ConversationId::new();
            f.shared
                .store()
                .open_direct(conversation, UserId::new())
                .unwrap();
            let id = ClientMsgId::new();
            f.shared
                .store()
                .queue_send(conversation, id, "hi", 1)
                .unwrap();
            first.push(id);
        }
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        assert_eq!(sends(&out).len(), MAX_SENDS_AT_ONCE);
        let (_, out) = f.frame(send_ack(first[0], 1));
        assert_eq!(sends(&out).len(), 5, "an ack lets the rest go");
    }

    #[test]
    fn a_backlog_is_acknowledged_once_with_the_highest_seq() {
        let mut f = fixture();
        for seq in 1..=300 {
            f.frame(Body::Deliver(entry(
                f.conversation,
                f.peer,
                seq,
                EntryKind::Message,
            )));
        }
        let added = f
            .events()
            .into_iter()
            .filter(|event| matches!(event, Event::MessageAdded(_)))
            .count();
        assert_eq!(added, 300);
        // A replay of an entry held already is no new message, but is acknowledged again.
        f.frame(Body::Deliver(entry(
            f.conversation,
            f.peer,
            5,
            EntryKind::Message,
        )));
        assert!(f.events().is_empty());
        assert!(f.engine.acks_due().is_some());
        let mut out = Vec::new();
        f.engine.flush_acks(&mut out);
        assert_eq!(
            out,
            [Body::Ack(v1::Ack {
                conversation_id: bytes(f.conversation.0),
                seq: 300,
            })]
        );
    }

    #[test]
    fn a_retryable_error_retries_with_the_same_id_and_a_refusal_fails_the_row() {
        let mut f = fixture();
        let (a, b) = (f.queue("a"), f.queue("b"));
        let mut out = Vec::new();
        f.engine.start(1_000, &mut out);
        let busy = v1::Error {
            code: ErrorCode::Unavailable.into(),
            retryable: true,
            client_msg_id: Some(bytes(a.0)),
            ..Default::default()
        };
        let mut out = Vec::new();
        f.engine
            .on_frame(Body::Error(busy), Instant::now(), 1_000, &mut out);
        assert!(sends(&out).is_empty(), "a waits, and b waits behind it");
        let due = f.engine.retry_due(1_000).expect("a retry is scheduled");
        assert!((1_500..=2_000).contains(&due), "{due}");
        let mut out = Vec::new();
        f.engine.wake(due, &mut out);
        assert_eq!(sends(&out), [bytes(a.0)], "the same client_msg_id again");

        let refused = v1::Error {
            code: ErrorCode::NotContact.into(),
            message: "not a contact".to_owned(),
            client_msg_id: Some(bytes(a.0)),
            ..Default::default()
        };
        let mut out = Vec::new();
        f.engine
            .on_frame(Body::Error(refused), Instant::now(), due, &mut out);
        assert_eq!(sends(&out), [bytes(b.0)], "the next row proceeds");
        let events = f.events();
        assert!(
            matches!(&events[..], [Event::SendFailed { client_msg_id, kind: OutboxKind::Send, error, .. }]
            if *client_msg_id == a && error.code() == "not_contact")
        );
        assert!(
            f.shared
                .store()
                .message(f.conversation, a)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_edit_of_a_message_in_flight_waits_for_it_and_applies_on_its_ack() {
        let mut f = fixture();
        let original = f.queue("helo");
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        let message = f
            .shared
            .store()
            .message(f.conversation, original)
            .unwrap()
            .unwrap();
        let edit = ClientMsgId::new();
        f.shared
            .store()
            .queue_change(
                f.conversation,
                edit,
                OutboxKind::Edit,
                &message,
                Some("hello"),
                Some(original),
                2,
            )
            .unwrap();
        let mut out = Vec::new();
        f.engine.wake(0, &mut out);
        assert!(
            sends(&out).is_empty(),
            "the edit waits for the original's SendAck"
        );
        let (_, out) = f.frame(send_ack(original, 1));
        assert_eq!(sends(&out), [bytes(edit.0)]);
        f.events();
        f.frame(send_ack(edit, 2));
        let events = f.events();
        assert!(matches!(&events[..], [Event::MessageEdited(message)]
            if message.body.as_deref() == Some("hello") && message.edited_at == Some(102)));
    }

    #[test]
    fn an_answer_closes_its_card_and_the_card_is_reported_changed() {
        let mut f = fixture();
        let card = card_entry(f.conversation, f.me, 1);
        f.frame(Body::Deliver(card.clone()));
        f.events();
        f.frame(Body::Deliver(answer_entry(
            f.conversation,
            f.peer,
            2,
            &card,
        )));
        let events = f.events();
        assert!(matches!(&events[..], [
            Event::MessageAdded(answer),
            Event::MessageEdited(closed),
            Event::ConversationChanged(_),
        ] if answer.kind == MessageKind::Answer && answer.card_seq == Some(1)
            && closed.seq == Some(1) && closed.answer_seq == Some(2)));
    }

    #[test]
    fn the_ack_of_an_answer_closes_its_card() {
        let mut f = fixture();
        let card = card_entry(f.conversation, f.peer, 1);
        f.frame(Body::Deliver(card));
        let answer = ClientMsgId::new();
        f.shared
            .store()
            .queue_content(
                f.conversation,
                answer,
                MessageKind::Answer,
                "{}",
                Some(1),
                1,
            )
            .unwrap();
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        f.events();
        f.frame(send_ack(answer, 2));
        let events = f.events();
        assert!(
            matches!(&events[..], [Event::MessageSent(sent), Event::MessageEdited(closed)]
            if sent.client_msg_id == answer && closed.answer_seq == Some(2))
        );
    }

    #[test]
    fn receipts_report_only_forward_moves() {
        let mut f = fixture();
        let (conversation, peer) = (f.conversation, f.peer);
        let receipt = |delivered, read| {
            Body::Receipt(v1::Receipt {
                conversation_id: bytes(conversation.0),
                positions: Some(v1::receipt::Positions::Direct(v1::DirectReceipt {
                    user_id: bytes(peer.0),
                    delivered_seq: delivered,
                    read_seq: read,
                })),
            })
        };
        f.frame(receipt(5, 5));
        f.frame(receipt(4, 3));
        let events = f.events();
        assert_eq!(
            events,
            [Event::ReceiptChanged {
                conversation_id: f.conversation,
                peer_delivered_seq: 5,
                peer_read_seq: 5,
            }]
        );
    }

    #[test]
    fn a_contact_event_is_reported_and_the_conversations_are_listed_again() {
        let mut f = fixture();
        let (_, out) = f.frame(Body::ContactEvent(v1::ContactEvent {
            user_id: bytes(f.peer.0),
            state: v1::ContactState::Blocked.into(),
        }));
        assert!(matches!(&out[..], [Body::Request(request)]
            if matches!(request.body, Some(request::Body::ListConversations(_)))));
        assert_eq!(
            f.events(),
            [Event::ContactChanged(Contact {
                user_id: f.peer,
                state: ContactState::Blocked,
            })]
        );
    }

    #[test]
    fn an_activity_event_becomes_activity_changed_with_a_local_expiry() {
        let mut f = fixture();
        let (conversation, peer) = (f.conversation, f.peer);
        let activity = move |conversation_id: Vec<u8>, state: v1::ActivityState, ttl_ms| {
            Body::ActivityEvent(v1::ActivityEvent {
                conversation_id,
                user_id: bytes(peer.0),
                state: state.into(),
                label: Some("running tests".to_owned()),
                ttl_ms,
            })
        };
        let working = activity(bytes(conversation.0), v1::ActivityState::Working, 30_000);
        let idle = activity(bytes(conversation.0), v1::ActivityState::Idle, 0);
        let unspecified = activity(bytes(conversation.0), v1::ActivityState::Unspecified, 1);
        let nameless = activity(vec![1, 2], v1::ActivityState::Typing, 30_000);
        for body in [working, idle, unspecified, nameless] {
            let mut out = Vec::new();
            let back = f.engine.on_frame(body, Instant::now(), 5_000, &mut out);
            assert_eq!((back, out), (None, Vec::new()));
        }
        let changed = move |state, expires_at_ms| {
            Event::ActivityChanged(Activity {
                conversation_id: conversation,
                user_id: peer,
                state,
                label: Some("running tests".to_owned()),
                expires_at_ms,
            })
        };
        assert_eq!(
            f.events(),
            [
                changed(ActivityState::Working, 35_000),
                changed(ActivityState::Idle, 5_000),
            ]
        );
    }

    #[test]
    fn while_hiding_presence_only_the_users_own_presence_is_reported() {
        let mut f = fixture();
        let (me, peer) = (f.me, f.peer);
        let online = |user: UserId| {
            Body::PresenceEvent(v1::PresenceEvent {
                presence: Some(v1::Presence {
                    user_id: bytes(user.0),
                    state: v1::PresenceState::Online.into(),
                    last_seen: None,
                }),
            })
        };
        let changed = |user_id| {
            Event::PresenceChanged(Presence {
                user_id,
                state: PresenceState::Online,
                last_seen_ms: None,
            })
        };

        f.shared.learned_presence_sharing(me, false);
        f.frame(online(peer));
        f.frame(online(me));
        assert_eq!(f.events(), [changed(me)]);

        // Another user's setting (signed out since) does not hide anything.
        f.shared.learned_presence_sharing(UserId::new(), false);
        f.frame(online(peer));
        f.shared.learned_presence_sharing(me, true);
        f.frame(online(peer));
        assert_eq!(f.events(), [changed(peer), changed(peer)]);
    }

    #[test]
    fn a_presence_event_becomes_presence_changed() {
        let mut f = fixture();
        let peer = f.peer;
        let presence = |user_id: Vec<u8>, state: v1::PresenceState, last_seen| {
            Body::PresenceEvent(v1::PresenceEvent {
                presence: Some(v1::Presence {
                    user_id,
                    state: state.into(),
                    last_seen,
                }),
            })
        };
        f.frame(presence(bytes(peer.0), v1::PresenceState::Online, None));
        f.frame(presence(
            bytes(peer.0),
            v1::PresenceState::Offline,
            Some(1_700_000_040_000_000),
        ));
        f.frame(presence(bytes(peer.0), v1::PresenceState::Unknown, None));
        f.frame(presence(vec![7], v1::PresenceState::Online, None));
        let (back, out) = f.frame(Body::PresenceEvent(v1::PresenceEvent { presence: None }));
        assert_eq!((back, out), (None, Vec::new()));
        let changed = move |state, last_seen_ms| {
            Event::PresenceChanged(Presence {
                user_id: peer,
                state,
                last_seen_ms,
            })
        };
        assert_eq!(
            f.events(),
            [
                changed(PresenceState::Online, None),
                changed(PresenceState::Offline, Some(1_700_000_040_000)),
                changed(PresenceState::Unknown, None),
            ]
        );
    }

    #[test]
    fn listings_fill_in_a_conversation_learned_from_a_delivery() {
        let mut f = fixture();
        let unknown = ConversationId::new();
        let (_, out) = f.frame(Body::Deliver(entry(unknown, f.peer, 1, EntryKind::Message)));
        let Some(Body::Request(listing)) = out.first() else {
            panic!("a new conversation is listed");
        };
        let summary = v1::ConversationSummary {
            conversation_id: bytes(unknown.0),
            kind: v1::ConversationKind::Direct.into(),
            last_seq: 1,
            unread: 1,
            members: vec![bytes(f.me.0), bytes(f.peer.0)],
            updated_at: 101,
            ..Default::default()
        };
        f.events();
        let (back, _) = f.frame(Body::Response(v1::Response {
            request_id: listing.request_id,
            body: Some(response::Body::Conversations(v1::ConversationList {
                conversations: vec![summary],
            })),
        }));
        assert!(back.is_none());
        let events = f.events();
        assert!(
            matches!(&events[..], [Event::ConversationChanged(conversation)]
            if conversation.kind == ConversationKind::Direct && conversation.peer == Some(f.peer))
        );
        // An answer to the app's own request is handed back to the connection.
        let (back, _) = f.frame(Body::Response(v1::Response {
            request_id: 1,
            body: Some(response::Body::Done(v1::Done {})),
        }));
        assert!(back.is_some());
    }

    #[test]
    fn an_agents_waiting_request_and_other_changes_reach_the_owner_as_events() {
        let mut f = fixture();
        let (agent, user) = (UserId(Uuid::now_v7()), UserId(Uuid::now_v7()));
        let event = |state: v1::ContactState| {
            Body::AgentContactEvent(v1::AgentContactEvent {
                agent_user_id: bytes(agent.0),
                user_id: bytes(user.0),
                state: state.into(),
            })
        };
        let (back, out) = f.frame(event(v1::ContactState::RequestedIn));
        assert_eq!((back, out), (None, Vec::new()));
        assert_eq!(
            f.events(),
            [Event::AgentRequestWaiting {
                agent,
                requester: user
            }]
        );
        f.frame(event(v1::ContactState::Accepted));
        assert_eq!(
            f.events(),
            [Event::AgentContactChanged {
                agent,
                user,
                state: ContactState::Accepted
            }]
        );
    }

    #[test]
    fn agent_settings_and_outgoing_actions_become_events() {
        let mut f = fixture();
        let wire = v1::AgentSettings {
            inbound: v1::InboundPolicy::Contacts.into(),
            requests: v1::OutgoingPolicy::Ask.into(),
            chats: v1::OutgoingPolicy::Allowed.into(),
            groups: v1::OutgoingPolicy::Off.into(),
            calls: v1::OutgoingPolicy::Ask.into(),
        };
        let (back, out) = f.frame(Body::AgentSettingsEvent(v1::AgentSettingsEvent {
            settings: Some(wire),
        }));
        assert_eq!((back, out), (None, Vec::new()));
        assert_eq!(
            f.events(),
            [Event::AgentSettingsChanged(AgentSettings {
                inbound: crate::InboundPolicy::Contacts,
                requests: crate::OutgoingPolicy::Ask,
                chats: crate::OutgoingPolicy::Allowed,
                groups: crate::OutgoingPolicy::Off,
                calls: crate::OutgoingPolicy::Ask,
            })]
        );
        let (agent, target, action) = (UserId::new(), UserId::new(), Uuid::now_v7());
        let (back, _) = f.frame(Body::OutgoingActionEvent(v1::OutgoingActionEvent {
            action: Some(v1::OutgoingAction {
                action_id: bytes(action),
                agent_user_id: bytes(agent.0),
                kind: v1::OutgoingKind::Call.into(),
                target_user_id: bytes(target.0),
                state: v1::OutgoingState::Approved.into(),
                created_at: 2_000_000,
                resolved_at: 3_000_000,
                ..Default::default()
            }),
        }));
        assert_eq!(back, None);
        let events = f.events();
        let [Event::OutgoingActionChanged(changed)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(changed.action_id, action.to_string());
        assert_eq!(
            (changed.agent, changed.target, changed.kind, changed.state),
            (
                agent,
                Some(target),
                crate::OutgoingKind::Call,
                crate::OutgoingState::Approved
            )
        );
        assert_eq!(
            (changed.created_at_ms, changed.resolved_at_ms),
            (2_000, Some(3_000))
        );
        // Unreadable ones are dropped.
        f.frame(Body::AgentSettingsEvent(v1::AgentSettingsEvent {
            settings: Some(v1::AgentSettings::default()),
        }));
        f.frame(Body::OutgoingActionEvent(v1::OutgoingActionEvent {
            action: None,
        }));
        assert_eq!(f.events(), []);
    }

    #[test]
    fn conversation_flags_update_the_store_and_unknown_ones_are_listed() {
        let mut f = fixture();
        let flags = |conversation: ConversationId, hidden, peer_deleted| {
            Body::ConversationFlags(v1::ConversationFlags {
                conversation_id: bytes(conversation.0),
                hidden,
                peer_deleted,
                audit: None,
            })
        };
        let (back, out) = f.frame(flags(f.conversation, true, true));
        assert_eq!((back, out), (None, Vec::new()));
        let events = f.events();
        assert!(
            matches!(&events[..], [Event::ConversationChanged(conversation)]
            if conversation.hidden && conversation.peer_deleted),
            "{events:?}"
        );
        // The same flags again change nothing; a deleted peer stays deleted.
        f.frame(flags(f.conversation, true, true));
        assert_eq!(f.events(), []);
        f.frame(flags(f.conversation, false, false));
        let stored = {
            let store = f.shared.store();
            store.conversation(f.conversation).unwrap().unwrap()
        };
        assert!(!stored.hidden && stored.peer_deleted);

        let (_, out) = f.frame(flags(ConversationId::new(), true, false));
        assert!(matches!(&out[..], [Body::Request(request)]
            if matches!(&request.body, Some(request::Body::ListConversations(list)) if list.include_hidden)));
    }

    #[test]
    fn a_listing_brings_the_flags() {
        let f = fixture();
        let summary = v1::ConversationSummary {
            conversation_id: bytes(f.conversation.0),
            kind: v1::ConversationKind::Direct.into(),
            members: vec![bytes(f.me.0), bytes(f.peer.0)],
            hidden: true,
            peer_deleted: true,
            ..Default::default()
        };
        assert_eq!(
            f.shared
                .store()
                .apply_summary(&summary)
                .unwrap()
                .map(|c| (c.hidden, c.peer_deleted)),
            Some((true, true))
        );
        let shown = v1::ConversationSummary {
            hidden: false,
            peer_deleted: false,
            ..summary
        };
        let stored = f.shared.store().apply_summary(&shown).unwrap().unwrap();
        assert!(!stored.hidden && stored.peer_deleted);
    }

    #[test]
    fn a_read_is_sent_once_and_confirmed_by_the_read_position() {
        let mut f = fixture();
        f.frame(Body::Deliver(entry(
            f.conversation,
            f.peer,
            1,
            EntryKind::Message,
        )));
        f.shared.store().mark_read(f.conversation, 1).unwrap();
        let mut out = Vec::new();
        f.engine.wake(0, &mut out);
        f.engine.wake(0, &mut out);
        assert_eq!(
            out,
            [Body::ReadUpTo(ReadUpTo {
                conversation_id: bytes(f.conversation.0),
                seq: 1,
            })]
        );
        f.frame(Body::ReadPosition(v1::ReadPosition {
            conversation_id: bytes(f.conversation.0),
            read_seq: 1,
        }));
        assert!(f.shared.store().unsynced_reads().unwrap().is_empty());
    }

    #[test]
    fn many_read_positions_and_acks_are_produced_a_turn_at_a_time() {
        let mut f = fixture();
        for _ in 0..45 {
            let conversation = ConversationId::new();
            let mut store = f.shared.store();
            store.open_direct(conversation, f.peer).unwrap();
            drop(store);
            f.frame(Body::Deliver(entry(
                conversation,
                f.peer,
                1,
                EntryKind::Message,
            )));
            f.shared.store().mark_read(conversation, 1).unwrap();
        }
        let reads = |out: &[Body]| {
            out.iter()
                .filter(|body| matches!(body, Body::ReadUpTo(_)))
                .count()
        };
        let mut turns = Vec::new();
        while turns.is_empty() || f.engine.backlog() {
            let mut out = Vec::new();
            f.engine.wake(0, &mut out);
            turns.push(reads(&out));
        }
        assert_eq!(turns, [20, 20, 5]);

        let mut acks = Vec::new();
        while f.engine.acks_due().is_some() {
            let mut out = Vec::new();
            f.engine.flush_acks(&mut out);
            acks.push(out.len());
        }
        assert_eq!(acks, [20, 20, 5]);
    }

    #[test]
    fn a_delivery_that_cannot_be_stored_ends_the_connection_unacknowledged() {
        let mut f = fixture();
        let deliver = |seq| Body::Deliver(entry(f.conversation, f.peer, seq, EntryKind::Message));
        let (first, second, third) = (deliver(1), deliver(2), deliver(3));
        f.frame(first);
        f.shared.store().set_read_only(true);
        f.frame(second.clone());
        // An Ack of 3 on this connection would acknowledge 2, which was never stored.
        assert!(f.engine.broken(), "the connection must end");
        f.engine.stop();

        // The next connection: the gateway syncs from the last Ack again.
        f.shared.store().set_read_only(false);
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        assert!(!f.engine.broken());
        f.frame(second);
        f.frame(third);
        let mut out = Vec::new();
        f.engine.flush_acks(&mut out);
        assert_eq!(
            out,
            [Body::Ack(v1::Ack {
                conversation_id: bytes(f.conversation.0),
                seq: 3,
            })]
        );
        let held = f.shared.store().messages(f.conversation, None, 10).unwrap();
        assert_eq!(held.len(), 3);
    }

    #[test]
    fn an_app_that_stops_reading_is_told_that_events_were_lost() {
        let (sender, mut events) = mpsc::channel(3);
        let shared = Shared::new(Store::open(":memory:", None).unwrap(), sender);
        for _ in 0..5 {
            shared.emit(Event::SignedOut);
        }
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            seen.push(event);
        }
        assert_eq!(
            seen,
            [Event::SignedOut, Event::SignedOut, Event::EventsLost]
        );
        shared.emit(Event::DeviceRemoved);
        assert_eq!(events.try_recv(), Ok(Event::DeviceRemoved));
    }

    #[test]
    fn a_dropped_connection_sends_the_row_in_flight_again() {
        let mut f = fixture();
        let a = f.queue("a");
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        assert_eq!(sends(&out), [bytes(a.0)]);
        f.engine.stop();
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        assert_eq!(sends(&out), [bytes(a.0)]);
        let _ = f.me;
    }

    fn call_frame(f: &mut Fixture, body: Body, now_ms: i64) {
        let mut out = Vec::new();
        let back = f.engine.on_frame(body, Instant::now(), now_ms, &mut out);
        assert_eq!((back, out), (None, Vec::new()));
    }

    #[test]
    fn call_frames_become_call_events() {
        let mut f = fixture();
        let (call, peer, device) = (CallId::new(), f.peer, DeviceId::new());
        let id = bytes(call.0);
        let frames = [
            Body::CallIncoming(v1::CallIncoming {
                call_id: id.clone(),
                caller_user_id: bytes(peer.0),
                offer_sdp: "v=0\nm=audio 9 UDP/TLS/RTP/SAVPF 111\n".to_owned(),
                media: vec![v1::CallMedia::Audio.into()],
                expires_at: 1_700_000_030_000_000,
                expires_in_ms: 30_000,
            }),
            Body::CallAccepted(v1::CallAccepted {
                call_id: id.clone(),
                answer_sdp: "v=0\nm=audio 9\n".to_owned(),
                answered_device_id: bytes(device.0),
            }),
            Body::CallTaken(v1::CallTaken {
                call_id: id.clone(),
            }),
            Body::CallEnded(v1::CallEnded {
                call_id: id.clone(),
                reason: v1::CallEndReason::Completed.into(),
                duration_s: Some(42),
            }),
            Body::CallEnded(v1::CallEnded {
                call_id: id.clone(),
                reason: 99,
                duration_s: None,
            }),
            Body::PeerCallIce(v1::CallIce {
                call_id: id.clone(),
                candidate: "candidate:1 1 udp 2122260223 192.0.2.1 54321 typ host".to_owned(),
                sdp_mid: Some("0".to_owned()),
                sdp_mline_index: Some(0),
                end_of_candidates: false,
                username_fragment: Some("abcd".to_owned()),
            }),
            Body::PeerCallRenegotiate(v1::CallRenegotiate {
                call_id: id.clone(),
                sdp: "v=0\nm=audio 9\n".to_owned(),
                r#type: v1::CallSdpType::Offer.into(),
            }),
            Body::CallHistoryChanged(v1::CallHistoryChanged {
                latest_ended_at: Some(1_700_000_040_123_456),
            }),
            Body::CallHistoryChanged(v1::CallHistoryChanged {
                latest_ended_at: None,
            }),
        ];
        for body in frames {
            call_frame(&mut f, body, 5_000);
        }
        let call_event = |event| Event::Call(event);
        assert_eq!(
            f.events(),
            [
                call_event(CallEvent::Incoming {
                    call_id: call,
                    caller_id: peer,
                    offer_sdp: "v=0\nm=audio 9 UDP/TLS/RTP/SAVPF 111\n".to_owned(),
                    expires_at_ms: 35_000,
                }),
                call_event(CallEvent::Accepted {
                    call_id: call,
                    answer_sdp: "v=0\nm=audio 9\n".to_owned(),
                    answered_device_id: device,
                }),
                call_event(CallEvent::Taken { call_id: call }),
                call_event(CallEvent::Ended {
                    call_id: call,
                    reason: CallEndReason::Completed,
                    duration_s: Some(42),
                }),
                call_event(CallEvent::Ended {
                    call_id: call,
                    reason: CallEndReason::Failed,
                    duration_s: None,
                }),
                call_event(CallEvent::PeerIce {
                    call_id: call,
                    candidate: IceCandidate {
                        candidate: "candidate:1 1 udp 2122260223 192.0.2.1 54321 typ host"
                            .to_owned(),
                        sdp_mid: Some("0".to_owned()),
                        sdp_mline_index: Some(0),
                        username_fragment: Some("abcd".to_owned()),
                        end_of_candidates: false,
                    },
                }),
                call_event(CallEvent::PeerRenegotiate {
                    call_id: call,
                    sdp: "v=0\nm=audio 9\n".to_owned(),
                    kind: SdpKind::Offer,
                }),
                call_event(CallEvent::HistoryChanged {
                    latest_ended_at_ms: Some(1_700_000_040_123),
                }),
                call_event(CallEvent::HistoryChanged {
                    latest_ended_at_ms: None,
                }),
            ]
        );
    }

    #[test]
    fn call_errors_carry_the_server_code() {
        let mut f = fixture();
        let call = CallId::new();
        let cases = [
            (
                v1::ErrorCode::AlreadyAnswered,
                CallErrorCode::AlreadyAnswered,
                "already_answered",
                None,
            ),
            (
                v1::ErrorCode::CallNotFound,
                CallErrorCode::CallNotFound,
                "call_not_found",
                None,
            ),
            (
                v1::ErrorCode::InCall,
                CallErrorCode::InCall,
                "in_call",
                None,
            ),
            (
                v1::ErrorCode::CallLimit,
                CallErrorCode::CallLimit,
                "call_limit",
                None,
            ),
            (
                v1::ErrorCode::NotContact,
                CallErrorCode::NotContact,
                "not_contact",
                None,
            ),
            (
                v1::ErrorCode::Invalid,
                CallErrorCode::Invalid,
                "invalid",
                None,
            ),
            (
                v1::ErrorCode::RateLimited,
                CallErrorCode::RateLimited,
                "rate_limited",
                Some(60),
            ),
            (
                v1::ErrorCode::NotAvailable,
                CallErrorCode::NotAvailable,
                "not_available",
                None,
            ),
            (
                v1::ErrorCode::Unavailable,
                CallErrorCode::Unavailable,
                "unavailable",
                None,
            ),
            (
                v1::ErrorCode::NotMember,
                CallErrorCode::Other,
                "not_member",
                None,
            ),
        ];
        for (wire, _, _, retry_after_s) in cases {
            call_frame(
                &mut f,
                Body::CallError(v1::CallError {
                    call_id: bytes(call.0),
                    code: wire.into(),
                    message: "refused".to_owned(),
                    retryable: retry_after_s.is_some(),
                    retry_after_s,
                    action_id: None,
                }),
                0,
            );
        }
        let expected: Vec<Event> = cases
            .iter()
            .map(|(_, code, name, retry_after_s)| {
                Event::Call(CallEvent::Error {
                    call_id: call,
                    code: *code,
                    error: SdkError::Server {
                        code: (*name).to_owned(),
                        message: "refused".to_owned(),
                        retryable: retry_after_s.is_some(),
                        retry_after_s: *retry_after_s,
                        action_id: None,
                    },
                })
            })
            .collect();
        assert_eq!(f.events(), expected);
    }

    #[test]
    fn a_call_waiting_for_the_owner_names_the_action() {
        let mut f = fixture();
        let (call, action) = (CallId::new(), Uuid::now_v7());
        call_frame(
            &mut f,
            Body::CallError(v1::CallError {
                call_id: bytes(call.0),
                code: v1::ErrorCode::WaitingForOwner.into(),
                message: "waits for the owner".to_owned(),
                action_id: Some(bytes(action)),
                ..Default::default()
            }),
            0,
        );
        call_frame(
            &mut f,
            Body::CallError(v1::CallError {
                call_id: bytes(call.0),
                code: v1::ErrorCode::NotAllowedByOwner.into(),
                ..Default::default()
            }),
            0,
        );
        let events = f.events();
        let [
            Event::Call(CallEvent::Error {
                code: waiting,
                error,
                ..
            }),
            Event::Call(CallEvent::Error { code: off, .. }),
        ] = &events[..]
        else {
            panic!("{events:?}");
        };
        assert_eq!(*waiting, CallErrorCode::WaitingForOwner);
        assert_eq!(error.code(), "waiting_for_owner");
        assert_eq!(error.action_id(), Some(action.to_string().as_str()));
        assert_eq!(*off, CallErrorCode::NotAllowedByOwner);
    }

    #[test]
    fn call_frames_with_unreadable_ids_are_dropped() {
        let mut f = fixture();
        let call = bytes(CallId::new().0);
        let frames = [
            Body::CallIncoming(v1::CallIncoming {
                call_id: vec![1, 2],
                caller_user_id: bytes(f.peer.0),
                offer_sdp: "v=0\n".to_owned(),
                ..Default::default()
            }),
            Body::CallIncoming(v1::CallIncoming {
                call_id: call.clone(),
                caller_user_id: vec![3],
                offer_sdp: "v=0\n".to_owned(),
                ..Default::default()
            }),
            Body::CallAccepted(v1::CallAccepted {
                call_id: call.clone(),
                answer_sdp: "v=0\n".to_owned(),
                answered_device_id: Vec::new(),
            }),
            Body::CallTaken(v1::CallTaken { call_id: vec![] }),
            Body::CallEnded(v1::CallEnded {
                call_id: vec![9],
                ..Default::default()
            }),
            Body::CallError(v1::CallError {
                call_id: vec![9],
                ..Default::default()
            }),
            Body::PeerCallIce(v1::CallIce {
                call_id: vec![9],
                ..Default::default()
            }),
            Body::PeerCallRenegotiate(v1::CallRenegotiate {
                call_id: vec![9],
                sdp: "v=0\n".to_owned(),
                r#type: v1::CallSdpType::Answer.into(),
            }),
            Body::PeerCallRenegotiate(v1::CallRenegotiate {
                call_id: call,
                sdp: "v=0\n".to_owned(),
                r#type: v1::CallSdpType::Unspecified.into(),
            }),
        ];
        for body in frames {
            call_frame(&mut f, body, 0);
        }
        assert_eq!(f.events(), []);
    }

    #[test]
    fn call_sync_reports_the_calls_it_does_not_list_as_gone() {
        let mut f = fixture();
        let (invited, ringing, accepted, ended, refused) = (
            CallId::new(),
            CallId::new(),
            CallId::new(),
            CallId::new(),
            CallId::new(),
        );
        let peer = f.peer;
        f.shared.call_live(invited);
        f.shared.call_live(refused);
        let incoming = |call: CallId| {
            Body::CallIncoming(v1::CallIncoming {
                call_id: bytes(call.0),
                caller_user_id: bytes(peer.0),
                offer_sdp: "v=0\n".to_owned(),
                expires_in_ms: 1_000,
                ..Default::default()
            })
        };
        call_frame(&mut f, incoming(ringing), 0);
        call_frame(&mut f, incoming(ended), 0);
        call_frame(
            &mut f,
            Body::CallAccepted(v1::CallAccepted {
                call_id: bytes(accepted.0),
                answer_sdp: "v=0\n".to_owned(),
                answered_device_id: bytes(DeviceId::new().0),
            }),
            0,
        );
        call_frame(
            &mut f,
            Body::CallEnded(v1::CallEnded {
                call_id: bytes(ended.0),
                reason: v1::CallEndReason::Missed.into(),
                duration_s: None,
            }),
            0,
        );
        call_frame(
            &mut f,
            Body::CallError(v1::CallError {
                call_id: bytes(refused.0),
                code: v1::ErrorCode::CallNotFound.into(),
                ..Default::default()
            }),
            0,
        );
        f.events();

        let active = v1::CallState {
            call_id: bytes(accepted.0),
            peer_user_id: bytes(peer.0),
            direction: v1::CallDirection::Out.into(),
            status: v1::CallStatus::Active.into(),
            media: vec![v1::CallMedia::Audio.into()],
            offer_sdp: None,
            expires_at: None,
            expires_in_ms: None,
            answered_at: Some(1_700_000_000_123_999),
            this_device: true,
        };
        let listed_elsewhere = CallId::new();
        let ringing_here = v1::CallState {
            call_id: bytes(listed_elsewhere.0),
            direction: v1::CallDirection::In.into(),
            status: v1::CallStatus::Ringing.into(),
            offer_sdp: Some("v=0\n".to_owned()),
            expires_in_ms: Some(20_000),
            answered_at: None,
            this_device: false,
            ..active.clone()
        };
        let unreadable = v1::CallState {
            call_id: vec![1],
            ..active.clone()
        };
        call_frame(
            &mut f,
            Body::CallSync(v1::CallSync {
                calls: vec![active, ringing_here, unreadable],
            }),
            7_000,
        );
        let mut gone = vec![invited, ringing];
        gone.sort();
        let listed = vec![
            CallState {
                call_id: accepted,
                peer_user_id: peer,
                direction: CallDirection::Outgoing,
                status: CallStatus::Active,
                offer_sdp: None,
                expires_at_ms: None,
                answered_at_ms: Some(1_700_000_000_123),
                this_device: true,
            },
            CallState {
                call_id: listed_elsewhere,
                peer_user_id: peer,
                direction: CallDirection::Incoming,
                status: CallStatus::Ringing,
                offer_sdp: Some("v=0\n".to_owned()),
                expires_at_ms: Some(27_000),
                answered_at_ms: None,
                this_device: false,
            },
        ];
        assert!(listed[0].needs_ice_restart() && !listed[1].needs_ice_restart());
        assert_eq!(
            f.events(),
            [Event::Call(CallEvent::Synced {
                calls: listed,
                gone,
            })]
        );

        // The listed calls are the known ones now.
        call_frame(
            &mut f,
            Body::CallSync(v1::CallSync { calls: Vec::new() }),
            0,
        );
        let mut gone = vec![accepted, listed_elsewhere];
        gone.sort();
        assert_eq!(
            f.events(),
            [Event::Call(CallEvent::Synced {
                calls: Vec::new(),
                gone,
            })]
        );
    }

    #[test]
    fn call_sync_entries_with_an_unknown_kind_still_count_as_listed() {
        let mut f = fixture();
        let (odd_direction, odd_status) = (CallId::new(), CallId::new());
        f.shared.call_live(odd_direction);
        f.shared.call_live(odd_status);
        let state = |call: CallId| v1::CallState {
            call_id: bytes(call.0),
            peer_user_id: bytes(f.peer.0),
            direction: v1::CallDirection::Out.into(),
            status: v1::CallStatus::Active.into(),
            ..Default::default()
        };
        let calls = vec![
            v1::CallState {
                direction: v1::CallDirection::Unspecified.into(),
                ..state(odd_direction)
            },
            v1::CallState {
                status: v1::CallStatus::Unspecified.into(),
                ..state(odd_status)
            },
        ];
        call_frame(&mut f, Body::CallSync(v1::CallSync { calls }), 0);
        assert_eq!(
            f.events(),
            [Event::Call(CallEvent::Synced {
                calls: Vec::new(),
                gone: Vec::new(),
            })]
        );
    }

    #[test]
    fn a_refused_invite_is_not_live() {
        let mut f = fixture();
        let (refused, answered, incoming) = (CallId::new(), CallId::new(), CallId::new());
        let peer = f.peer;
        f.shared.call_invited(refused);
        f.shared.call_invited(answered);
        let error = |call: CallId, code: v1::ErrorCode| {
            Body::CallError(v1::CallError {
                call_id: bytes(call.0),
                code: code.into(),
                ..Default::default()
            })
        };
        call_frame(&mut f, error(refused, v1::ErrorCode::NotContact), 0);
        call_frame(
            &mut f,
            Body::CallAccepted(v1::CallAccepted {
                call_id: bytes(answered.0),
                answer_sdp: "v=0\n".to_owned(),
                answered_device_id: bytes(DeviceId::new().0),
            }),
            0,
        );
        // Once answered, the call exists: a refused frame of it does not end it.
        call_frame(&mut f, error(answered, v1::ErrorCode::CallLimit), 0);
        call_frame(
            &mut f,
            Body::CallIncoming(v1::CallIncoming {
                call_id: bytes(incoming.0),
                caller_user_id: bytes(peer.0),
                offer_sdp: "v=0\n".to_owned(),
                expires_in_ms: 1_000,
                ..Default::default()
            }),
            0,
        );
        call_frame(&mut f, error(incoming, v1::ErrorCode::AlreadyAnswered), 0);
        f.events();

        call_frame(
            &mut f,
            Body::CallSync(v1::CallSync { calls: Vec::new() }),
            0,
        );
        let mut gone = vec![answered, incoming];
        gone.sort();
        assert_eq!(
            f.events(),
            [Event::Call(CallEvent::Synced {
                calls: Vec::new(),
                gone,
            })]
        );
    }

    #[test]
    fn only_a_refusal_that_can_only_answer_an_invite_means_it_never_was_a_call() {
        let mut f = fixture();
        let error = |call: CallId, code: v1::ErrorCode| {
            Body::CallError(v1::CallError {
                call_id: bytes(call.0),
                code: code.into(),
                ..Default::default()
            })
        };
        let mut kept = Vec::new();
        for code in [
            v1::ErrorCode::CallLimit,
            v1::ErrorCode::Unavailable,
            v1::ErrorCode::Invalid,
            v1::ErrorCode::NotAvailable,
            v1::ErrorCode::AlreadyAnswered,
        ] {
            let call = CallId::new();
            f.shared.call_invited(call);
            // The refused frame was a buffered CallIce, say: the invite still stands.
            call_frame(&mut f, error(call, code), 0);
            kept.push(call);
        }
        for code in [
            v1::ErrorCode::InCall,
            v1::ErrorCode::NotContact,
            v1::ErrorCode::RateLimited,
            v1::ErrorCode::WaitingForOwner,
            v1::ErrorCode::NotAllowedByOwner,
        ] {
            let call = CallId::new();
            f.shared.call_invited(call);
            call_frame(&mut f, error(call, code), 0);
        }
        f.events();

        call_frame(
            &mut f,
            Body::CallSync(v1::CallSync { calls: Vec::new() }),
            0,
        );
        kept.sort();
        assert_eq!(
            f.events(),
            [Event::Call(CallEvent::Synced {
                calls: Vec::new(),
                gone: kept,
            })]
        );
    }

    #[test]
    fn the_first_call_sync_of_a_connection_keeps_the_calls_made_on_it_before() {
        let mut f = fixture();
        let empty_sync = |f: &mut Fixture| {
            call_frame(f, Body::CallSync(v1::CallSync { calls: Vec::new() }), 0);
            match f.events().as_slice() {
                [Event::Call(CallEvent::Synced { gone, .. })] => gone.clone(),
                events => panic!("one Synced, not {events:?}"),
            }
        };
        let (before, invited, accepted, refused) =
            (CallId::new(), CallId::new(), CallId::new(), CallId::new());
        f.shared.call_live(before);
        f.shared.set_calls_offered(Some(true));
        f.shared.call_invited(invited);
        f.shared.call_live(accepted);
        f.shared.call_invited(refused);
        // The gateway's CallSync went out before it read these frames.
        assert_eq!(empty_sync(&mut f), [before]);

        // Kept as unanswered invites: a refusal still means there never was a call.
        call_frame(
            &mut f,
            Body::CallError(v1::CallError {
                call_id: bytes(refused.0),
                code: v1::ErrorCode::NotContact.into(),
                ..Default::default()
            }),
            0,
        );
        f.events();
        f.shared.set_calls_offered(None);
        f.shared.set_calls_offered(Some(true));
        let mut gone = vec![invited, accepted];
        gone.sort();
        assert_eq!(empty_sync(&mut f), gone);
    }

    #[test]
    fn call_events_do_not_show_sdp_or_candidates_in_debug() {
        let secret_sdp = "v=0\nc=IN IP4 198.51.100.7\nm=audio 9\n";
        let secret_candidate = "candidate:1 1 udp 1 198.51.100.7 5000 typ host";
        let call_id = CallId::new();
        let events = [
            CallEvent::Incoming {
                call_id,
                caller_id: UserId::new(),
                offer_sdp: secret_sdp.to_owned(),
                expires_at_ms: 0,
            },
            CallEvent::Accepted {
                call_id,
                answer_sdp: secret_sdp.to_owned(),
                answered_device_id: DeviceId::new(),
            },
            CallEvent::PeerIce {
                call_id,
                candidate: IceCandidate {
                    candidate: secret_candidate.to_owned(),
                    username_fragment: Some("secret-ufrag".to_owned()),
                    ..IceCandidate::default()
                },
            },
            CallEvent::PeerRenegotiate {
                call_id,
                sdp: secret_sdp.to_owned(),
                kind: SdpKind::Answer,
            },
            CallEvent::Synced {
                calls: vec![CallState {
                    call_id,
                    peer_user_id: UserId::new(),
                    direction: CallDirection::Incoming,
                    status: CallStatus::Ringing,
                    offer_sdp: Some(secret_sdp.to_owned()),
                    expires_at_ms: None,
                    answered_at_ms: None,
                    this_device: true,
                }],
                gone: Vec::new(),
            },
        ];
        for event in events {
            let shown = format!("{:?}", Event::Call(event));
            assert!(!shown.contains("198.51.100.7"), "{shown}");
            assert!(!shown.contains("secret-ufrag"), "{shown}");
            assert!(shown.contains(&call_id.to_string()), "{shown}");
        }
    }
}
