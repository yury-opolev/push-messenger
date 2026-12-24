//! Emoji reactions (docs/reactions.md): setting one, and reading those held.

use std::sync::atomic::Ordering;

use push_domain::{ConversationId, MessageId};
use push_proto::v1::{SetReaction, request, response};
use uuid::Uuid;

use super::Client;
use super::requests::unexpected;
use crate::SdkError;
use crate::reactions::{Reaction, Revised, not_available};
use crate::store::bytes;

impl Client {
    /// Sets the user's reaction to a message to `emoji`, exactly one emoji, in place of the one
    /// before; `None` removes it. Answers the reaction as it is now. Fails with
    /// `not_available` unless the app set [`Config::reactions`](crate::Config::reactions) and
    /// the serving connection offers them.
    pub async fn set_reaction(
        &self,
        conversation: ConversationId,
        message: MessageId,
        emoji: Option<&str>,
    ) -> Result<Reaction, SdkError> {
        if !self.inner.shared.reactions.load(Ordering::SeqCst) {
            return Err(not_available());
        }
        let body = request::Body::SetReaction(SetReaction {
            change_id: bytes(Uuid::now_v7()),
            conversation_id: bytes(conversation.0),
            message_id: bytes(message.0),
            emoji: emoji.unwrap_or_default().to_owned(),
        });
        let response::Body::Reaction(event) = self.request(body).await? else {
            return Err(unexpected());
        };
        self.inner.shared.learn_reaction(&event)?;
        Revised::from_event(&event)
            .map(|now| now.reaction)
            .ok_or_else(unexpected)
    }

    /// The current reactions to a message as this device knows them. They change with
    /// [`Event::ReactionChanged`](crate::Event::ReactionChanged).
    pub fn reactions(&self, message: MessageId) -> Result<Vec<Reaction>, SdkError> {
        self.inner.shared.store().reactions(message)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use push_domain::UserId;
    use push_proto::v1::{Capability, Done, ReactionEvent, Ready, Request, Response, frame::Body};

    use super::*;
    use crate::testing::{FakeAuth, FakeGateway, Server, recv, recv_until, send};
    use crate::{Config, Event, Events, MemorySecretStore, Platform};

    const THUMB: &str = "\u{1f44d}";

    /// A signed-in client on a connection that offers reactions, its user, and the server side.
    async fn connected() -> (Client, Events, UserId, Server) {
        let auth = FakeAuth::start().await;
        let mut gateway = FakeGateway::start().await;
        let config = Config {
            reactions: true,
            ..Config::new(&auth.url, &gateway.url, ":memory:")
        };
        let (client, events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
        client
            .sign_in("a@example.com", "password", "phone", Platform::Ios)
            .await
            .unwrap();
        client.connect().unwrap();
        let mut socket = gateway.next().await;
        let Body::Identify(identify) = recv(&mut socket).await else {
            panic!("the first frame is not Identify");
        };
        let reactions = i32::from(Capability::Reactions);
        assert!(identify.capabilities.contains(&reactions));
        let (user, device) = *auth.identity.lock().unwrap();
        let ready = Ready {
            user_id: bytes(user.0),
            device_id: bytes(device.0),
            heartbeat_ms: 30_000,
            capabilities: vec![reactions],
            ..Ready::default()
        };
        send(&mut socket, Body::Ready(ready)).await;
        client
            .wait_connected(Duration::from_secs(10))
            .await
            .unwrap();
        (client, events, user, socket)
    }

    /// Answers the next `SetReaction` with what `reply` makes of it.
    async fn serve(socket: &mut Server, reply: impl Fn(SetReaction) -> response::Body) {
        let is_set = |body: &Body| {
            matches!(body, Body::Request(request)
                if matches!(request.body, Some(request::Body::SetReaction(_))))
        };
        let Body::Request(Request {
            request_id,
            body: Some(request::Body::SetReaction(set)),
        }) = recv_until(socket, is_set).await
        else {
            unreachable!("recv_until returns a SetReaction");
        };
        let body = Some(reply(set));
        send(socket, Body::Response(Response { request_id, body })).await;
    }

    fn accepted(set: SetReaction, user: UserId, rev: i64) -> response::Body {
        response::Body::Reaction(ReactionEvent {
            conversation_id: set.conversation_id,
            message_id: set.message_id,
            target_seq: 1,
            user_id: bytes(user.0),
            emoji: set.emoji,
            rev,
            target_sender_id: bytes(user.0),
        })
    }

    async fn told(events: &mut Events) -> Reaction {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), events.next())
                .await
                .expect("an event within 10 s")
                .expect("the client is open");
            if let Event::ReactionChanged(reaction) = event {
                return reaction;
            }
        }
    }

    #[tokio::test]
    async fn a_reaction_is_set_and_removed_and_the_app_is_told() {
        let (client, mut events, user, mut socket) = connected().await;
        let (conversation, message) = (ConversationId::new(), MessageId::new());
        for (emoji, rev) in [(Some(THUMB), 1), (None, 2)] {
            let (answer, ()) = tokio::join!(
                client.set_reaction(conversation, message, emoji),
                serve(&mut socket, |set| accepted(set, user, rev)),
            );
            let now = Reaction {
                conversation_id: conversation,
                message_id: message,
                user_id: user,
                emoji: emoji.map(str::to_owned),
            };
            assert_eq!(answer.unwrap(), now);
            assert_eq!(told(&mut events).await, now);
            let held: Vec<Reaction> = emoji.map(|_| now).into_iter().collect();
            assert_eq!(client.reactions(message).unwrap(), held);
        }
        client.close().await.unwrap();
    }

    #[tokio::test]
    async fn an_answer_that_is_no_reaction_is_an_error_and_stores_nothing() {
        let (client, _events, _user, mut socket) = connected().await;
        let message = MessageId::new();
        for reply in [
            response::Body::Done(Done {}),
            response::Body::Reaction(ReactionEvent::default()),
        ] {
            let (answer, ()) = tokio::join!(
                client.set_reaction(ConversationId::new(), message, Some(THUMB)),
                serve(&mut socket, |_| reply.clone()),
            );
            assert_eq!(answer.unwrap_err().code(), unexpected().code());
            assert_eq!(client.reactions(message).unwrap(), []);
        }
        client.close().await.unwrap();
    }

    #[tokio::test]
    async fn without_an_offer_nothing_is_sent() {
        let config = Config::new("http://127.0.0.1:9", "ws://127.0.0.1:9", ":memory:");
        let (client, _events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
        let refused = client
            .set_reaction(ConversationId::new(), MessageId::new(), None)
            .await;
        assert_eq!(refused.unwrap_err().code(), "not_available");
        assert_eq!(client.reactions(MessageId::new()).unwrap(), []);
        client.close().await.unwrap();
    }
}
