//! Reactions over the gRPC API, on the in-memory store.

use std::sync::Arc;

use prost::Message;
use push_domain::{
    ConversationId, DeviceId, Event, InMemoryStore, Messaging, RecordingNotifier, SendText,
    SystemClock, UserId,
};
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::internal::v1::notification::Kind;
use push_proto::internal::v1::{IdentifyRequest, Notification, RequestCall, SyncRequest};
use push_proto::v1::{
    self, Capability, ErrorCode, FetchHistory, ReactionCursor, ReactionEvent, ReactionsSeen,
    SeeReactions, SetReaction, SyncReactions, request, response,
};
use push_proto::{MAX_FRAME_BYTES, error_from_status, id_bytes, notify_channel};
use tonic::{Request, Status};
use uuid::Uuid;

use super::notifications;
use crate::grpc::MessagingApi;

const THUMB: &str = "\u{1f44d}";
const HEART: &str = "\u{2764}\u{fe0f}";

type Svc = Messaging<InMemoryStore, SystemClock, Arc<RecordingNotifier>>;

struct World {
    api: MessagingApi<InMemoryStore, SystemClock, Arc<RecordingNotifier>>,
    svc: Arc<Svc>,
    notifier: Arc<RecordingNotifier>,
    alice: (UserId, DeviceId),
    bob: (UserId, DeviceId),
    chat: ConversationId,
}

impl World {
    async fn new() -> Self {
        let notifier = Arc::new(RecordingNotifier::default());
        let store = InMemoryStore::default();
        let svc = Arc::new(Messaging::new(store, SystemClock, Arc::clone(&notifier)));
        let (alice, bob) = (person(&svc).await, person(&svc).await);
        svc.contact_request(alice.0, bob.0).await.unwrap();
        svc.contact_accept(bob.0, alice.0).await.unwrap();
        let chat = svc.open_direct(alice.0, bob.0).await.unwrap();
        Self {
            api: MessagingApi::new(Arc::clone(&svc)),
            svc,
            notifier,
            alice,
            bob,
            chat,
        }
    }

    /// A text of Alice's: its message id.
    async fn message(&self) -> Vec<u8> {
        let command = SendText {
            sender: self.alice.0,
            device: self.alice.1,
            conversation: self.chat,
            client_msg_id: Uuid::now_v7().into(),
            body: b"hi".to_vec(),
            client_ts: None,
        };
        id_bytes(self.svc.send_text(command).await.unwrap().message_id.0)
    }

    async fn ask(&self, user: UserId, body: request::Body) -> Result<response::Body, Status> {
        self.ask_as(user, body, true).await
    }

    /// Asks as a client that shows unseen reactions, or as one that does not.
    async fn ask_as(
        &self,
        user: UserId,
        body: request::Body,
        shows_unseen_reactions: bool,
    ) -> Result<response::Body, Status> {
        let call = RequestCall {
            shows_unseen_reactions,
            knows_contact_refusals: true,
            user_id: id_bytes(user.0),
            request: Some(v1::Request {
                request_id: 7,
                body: Some(body),
            }),
        };
        let answer = self.api.request(Request::new(call)).await?;
        Ok(answer.into_inner().body.unwrap())
    }

    async fn react(&self, message: &[u8], emoji: &str) -> Result<ReactionEvent, Status> {
        let set = SetReaction {
            change_id: id_bytes(Uuid::now_v7()),
            conversation_id: id_bytes(self.chat.0),
            message_id: message.to_vec(),
            emoji: emoji.to_owned(),
        };
        let answer = self
            .ask(self.bob.0, request::Body::SetReaction(set))
            .await?;
        let response::Body::Reaction(reaction) = answer else {
            panic!("not a reaction: {answer:?}");
        };
        Ok(reaction)
    }

    async fn unseen(&self, user: UserId) -> Option<ReactionEvent> {
        self.unseen_as(user, true).await
    }

    async fn unseen_as(&self, user: UserId, shows_unseen: bool) -> Option<ReactionEvent> {
        let list = request::Body::ListConversations(v1::ListConversations::default());
        let answer = self.ask_as(user, list, shows_unseen).await.unwrap();
        let response::Body::Conversations(list) = answer else {
            panic!("not conversations: {answer:?}");
        };
        let one = &list.conversations[0];
        assert_eq!(
            one.unseen_reactions,
            u32::from(one.unseen_reaction.is_some())
        );
        one.unseen_reaction.clone()
    }

    async fn sync(&self, rev: i64) -> v1::ReactionChanges {
        let cursor = ReactionCursor {
            conversation_id: id_bytes(self.chat.0),
            rev,
        };
        let sync = SyncReactions {
            cursors: vec![cursor],
        };
        let body = request::Body::SyncReactions(sync);
        let answer = self.ask(self.alice.0, body).await.unwrap();
        let response::Body::ReactionChanges(changes) = answer else {
            panic!("not changes: {answer:?}");
        };
        changes
    }
}

async fn person(svc: &Svc) -> (UserId, DeviceId) {
    let (user, device) = (UserId::new(), DeviceId::new());
    svc.device_registered(device, user).await.unwrap();
    (user, device)
}

#[tokio::test]
async fn a_reaction_is_answered_told_to_both_and_carried_by_history_and_catch_up() {
    let world = World::new().await;
    let message = world.message().await;
    world.notifier.take();

    let answer = world.react(&message, THUMB).await.unwrap();

    let expected = ReactionEvent {
        conversation_id: id_bytes(world.chat.0),
        message_id: message.clone(),
        target_seq: 1,
        user_id: id_bytes(world.bob.0.0),
        emoji: THUMB.to_owned(),
        rev: 1,
        target_sender_id: id_bytes(world.alice.0.0),
    };
    assert_eq!(answer, expected);
    let events = world.notifier.take();
    let sent: Vec<_> = events.iter().flat_map(notifications).collect();
    let mut channels = [
        notify_channel(world.alice.0.0),
        notify_channel(world.bob.0.0),
    ];
    channels.sort();
    let told: Vec<_> = sent.iter().map(|(channel, _)| channel.clone()).collect();
    assert_eq!(told, channels);
    for (_, payload) in &sent {
        let notification = Notification::decode(payload.as_slice()).unwrap();
        assert_eq!(
            notification.kind,
            Some(Kind::ReactionChanged(expected.clone()))
        );
    }

    let reaction = v1::Reaction {
        user_id: id_bytes(world.bob.0.0),
        emoji: THUMB.to_owned(),
        rev: 1,
    };
    let fetch = request::Body::FetchHistory(FetchHistory {
        conversation_id: id_bytes(world.chat.0),
        ..FetchHistory::default()
    });
    let answer = world.ask(world.alice.0, fetch).await.unwrap();
    let response::Body::History(page) = answer else {
        panic!("not history: {answer:?}");
    };
    assert_eq!(page.reaction_rev, Some(1));
    assert_eq!(page.entries[0].reactions, std::slice::from_ref(&reaction));

    let request = SyncRequest {
        device_id: id_bytes(world.bob.1.0),
        limit: 0,
    };
    let batch = world.api.sync(Request::new(request)).await.unwrap();
    assert_eq!(batch.into_inner().entries[0].reactions, [reaction]);
}

#[tokio::test]
async fn a_removed_reaction_is_an_empty_emoji_and_a_missed_one_comes_with_the_sync() {
    let world = World::new().await;
    let message = world.message().await;
    world.react(&message, HEART).await.unwrap();
    let removed = world.react(&message, "").await.unwrap();
    assert_eq!((removed.emoji.as_str(), removed.rev), ("", 2));

    let missed = world.sync(1).await;
    assert_eq!(missed.changes, [removed]);
    assert_eq!(missed.cursors[0].rev, 2);
    assert!(!missed.has_more);
    assert!(world.sync(2).await.changes.is_empty());
}

#[tokio::test]
async fn an_unseen_reaction_is_listed_until_it_is_seen_and_the_own_devices_are_told() {
    let world = World::new().await;
    let message = world.message().await;
    let reaction = world.react(&message, THUMB).await.unwrap();
    assert_eq!(world.unseen(world.alice.0).await, Some(reaction.clone()));
    assert_eq!(world.unseen(world.bob.0).await, None);
    assert_eq!(world.unseen_as(world.alice.0, false).await, None);
    world.notifier.take();

    let see = |conversation_id| {
        let see = SeeReactions {
            conversation_id,
            rev: reaction.rev,
        };
        world.ask(world.alice.0, request::Body::SeeReactions(see))
    };
    let chat = id_bytes(world.chat.0);
    let answer = see(chat.clone()).await.unwrap();
    assert_eq!(answer, response::Body::Done(v1::Done {}));

    assert_eq!(world.unseen(world.alice.0).await, None);
    let sent = notifications(&world.notifier.take()[0]);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, notify_channel(world.alice.0.0));
    let told = Notification::decode(sent[0].1.as_slice()).unwrap();
    let seen = ReactionsSeen {
        conversation_id: chat,
        rev: reaction.rev,
    };
    assert_eq!(told.kind, Some(Kind::ReactionsSeen(seen)));

    let refused = error_from_status(&see(id_bytes(Uuid::now_v7())).await.unwrap_err());
    assert_eq!(refused.code(), ErrorCode::NotMember);
}

#[tokio::test]
async fn refusals_carry_the_request_id_and_their_code() {
    let world = World::new().await;
    let message = world.message().await;
    for (target, emoji, code) in [
        (message.as_slice(), "hello", ErrorCode::Invalid),
        (&[1, 2], THUMB, ErrorCode::Invalid),
        (&[9; 16], THUMB, ErrorCode::TargetNotFound),
    ] {
        let error = error_from_status(&world.react(target, emoji).await.unwrap_err());
        assert_eq!((error.code(), error.request_id), (code, Some(7)));
    }
}

#[tokio::test]
async fn too_many_or_malformed_cursors_and_other_requests_are_invalid() {
    let world = World::new().await;
    let cursor = |id: Vec<u8>| ReactionCursor {
        conversation_id: id,
        rev: 0,
    };
    let sync = |cursors| request::Body::SyncReactions(SyncReactions { cursors });
    for body in [
        sync(vec![cursor(id_bytes(world.chat.0)); 501]),
        sync(vec![cursor(vec![1])]),
    ] {
        let status = world.ask(world.alice.0, body).await.unwrap_err();
        assert_eq!(error_from_status(&status).code(), ErrorCode::Invalid);
    }
    let other = request::Body::ListContacts(v1::ListContacts {});
    let refused = super::request(&world.svc, world.alice.0, other).await;
    let error = error_from_status(&refused.unwrap_err());
    assert_eq!(error.code(), ErrorCode::Invalid);
}

/// The largest answer to a sync: the most changes and the most cursors.
#[test]
fn a_full_answer_fits_a_frame() {
    let id = vec![7; 16];
    let change = ReactionEvent {
        conversation_id: id.clone(),
        message_id: id.clone(),
        target_seq: i64::MAX,
        user_id: id.clone(),
        emoji: "x".repeat(push_domain::MAX_EMOJI_BYTES),
        rev: i64::MAX,
        target_sender_id: id.clone(),
    };
    let cursor = ReactionCursor {
        conversation_id: id,
        rev: i64::MAX,
    };
    let changes = v1::ReactionChanges {
        changes: vec![change; push_domain::MAX_REACTION_CHANGES as usize],
        cursors: vec![cursor; push_domain::MAX_REACTION_CURSORS],
        has_more: true,
    };
    assert!(changes.encoded_len() < MAX_FRAME_BYTES - 1024);
}

#[tokio::test]
async fn the_service_offers_reactions() {
    let world = World::new().await;
    let request = IdentifyRequest {
        user_id: id_bytes(world.bob.0.0),
        device_id: id_bytes(world.bob.1.0),
        issued_at: chrono::Utc::now().timestamp(),
    };
    let answer = world.api.identify(Request::new(request)).await.unwrap();
    let offered = answer.into_inner().capabilities;
    for reactions in [Capability::Reactions, Capability::ReactionsSeen] {
        assert!(offered.contains(&reactions.into()), "{offered:?}");
    }
}

#[test]
fn other_events_tell_no_reaction() {
    let ring = Event::EntriesAvailable {
        users: vec![UserId::new()],
    };
    assert!(notifications(&ring).is_empty());
}
