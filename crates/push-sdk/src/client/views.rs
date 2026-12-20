use super::Client;
use crate::SdkError;
use crate::model::Conversation;

impl Client {
    /// Visible cached conversations, most recently changed first.
    pub fn conversations(&self) -> Result<Vec<Conversation>, SdkError> {
        self.conversations_with(false)
    }

    /// Cached conversations, including hidden ones when requested. History is retained.
    pub fn conversations_with(&self, include_hidden: bool) -> Result<Vec<Conversation>, SdkError> {
        Ok(self
            .inner
            .shared
            .store()
            .conversations()?
            .into_iter()
            .filter(|conversation| include_hidden || !conversation.hidden)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use push_proto::id_bytes;
    use push_proto::v1::{self, frame::Body, request, response};
    use uuid::Uuid;

    use crate::client::tests::Fixture;
    use crate::testing::{Server, recv, send};

    fn conversation_list(
        summary: &v1::ConversationSummary,
        hidden: bool,
        peer_deleted: bool,
        include_hidden: bool,
    ) -> response::Body {
        let mut summary = summary.clone();
        summary.hidden = hidden;
        summary.peer_deleted = hidden && peer_deleted;
        let conversations = if hidden && !include_hidden {
            Vec::new()
        } else {
            vec![summary]
        };
        response::Body::Conversations(v1::ConversationList { conversations })
    }

    async fn answer_lists(
        mut socket: Server,
        summary: v1::ConversationSummary,
        hidden: Arc<AtomicBool>,
        peer_deleted: bool,
    ) {
        loop {
            let Body::Request(request) = recv(&mut socket).await else {
                continue;
            };
            let body = match request.body {
                Some(request::Body::ListConversations(list)) => conversation_list(
                    &summary,
                    hidden.load(Ordering::SeqCst),
                    peer_deleted,
                    list.include_hidden,
                ),
                Some(request::Body::ListContacts(_)) => {
                    response::Body::Contacts(v1::ContactList::default())
                }
                _ => response::Body::Done(v1::Done {}),
            };
            send(
                &mut socket,
                Body::Response(v1::Response {
                    request_id: request.request_id,
                    body: Some(body),
                }),
            )
            .await;
        }
    }

    async fn refresh_after_missed_flags(peer_deleted: bool) {
        let mut fixture = Fixture::new().await;
        let (chat, peer) = fixture.conversation();
        let history = v1::Deliver {
            conversation_id: id_bytes(chat.0),
            message_id: id_bytes(Uuid::now_v7()),
            client_msg_id: id_bytes(Uuid::now_v7()),
            sender_id: id_bytes(peer.0),
            seq: 1,
            kind: v1::EntryKind::Message.into(),
            content_type: v1::ContentType::Text.into(),
            body: Some("history survives refresh".into()),
            ..Default::default()
        };
        fixture
            .client
            .inner
            .shared
            .store()
            .store_history(&[history])
            .unwrap();
        fixture.client.connect().unwrap();
        let socket = fixture.ready().await;
        let hidden = Arc::new(AtomicBool::new(false));
        let summary = v1::ConversationSummary {
            conversation_id: id_bytes(chat.0),
            kind: v1::ConversationKind::Direct.into(),
            members: vec![id_bytes(fixture.auth.user.0), id_bytes(peer.0)],
            ..Default::default()
        };
        let server = tokio::spawn(answer_lists(socket, summary, hidden.clone(), peer_deleted));
        assert_eq!(fixture.client.list_conversations().await.unwrap().len(), 1);
        // Another device hides the chat, or the server applies agent deletion.
        // No ConversationFlags frame reaches this client.
        hidden.store(true, Ordering::SeqCst);
        assert!(
            fixture
                .client
                .list_conversations()
                .await
                .unwrap()
                .is_empty()
        );
        let cached = fixture.client.conversation(chat).unwrap().unwrap();
        assert_eq!((cached.hidden, cached.peer_deleted), (true, peer_deleted));
        let recovered = fixture.client.list_conversations_with(true).await.unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(
            (recovered[0].hidden, recovered[0].peer_deleted),
            (true, peer_deleted)
        );
        assert_eq!(fixture.client.messages(chat, None, 10).unwrap().len(), 1);
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        fixture.client.close().await.unwrap();
    }

    #[tokio::test]
    async fn refresh_repairs_a_remote_hide_with_a_missing_notification() {
        refresh_after_missed_flags(false).await;
    }

    #[tokio::test]
    async fn refresh_repairs_agent_deletion_with_a_missing_notification() {
        refresh_after_missed_flags(true).await;
    }
}
