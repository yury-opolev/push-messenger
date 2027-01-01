//! The agent of a computer's session (docs/computers.md): its sign-in, and the other sessions of
//! its owner.

use std::sync::atomic::Ordering;

use push_proto::v1::{WorkFinished, request};

use super::proof::Proof;
use super::{Account, Client};
use crate::SdkError;
use crate::auth::Platform;
use crate::computers::{OtherSession, SessionSignIn};

impl Client {
    /// Signs the agent of a session in, on a new device. The first call for a session makes the
    /// agent. After the session's maximum age the SDK reports `SignedOut`: call this again. Then
    /// call [`Client::connect`], and [`Client::sign_out`] at the end, which removes the device.
    ///
    /// The server names why it refuses: `owner_sign_in_needed`, `computer_disconnected`,
    /// `computer_expired`, `not_connected` or `session_limit`.
    pub async fn sign_in_session(
        &self,
        session: SessionSignIn,
        device_name: &str,
        platform: Platform,
    ) -> Result<Account, SdkError> {
        self.sign_in_with(Proof::Session(session), device_name, platform)
            .await
    }

    /// Whether messages, edits or deletes of this client still wait for the server. A program
    /// that ends reads this: [`Client::sign_out`] erases them.
    pub fn has_unsent(&self) -> Result<bool, SdkError> {
        self.inner.shared.store().has_unsent()
    }

    /// Whether the session works without its owner's approval, for the messages queued from now on:
    /// another agent of the owner reads it with a text ([`crate::Message::approvals_off`]). The
    /// server drops it in every other chat, and from everybody who is not the agent of a session.
    /// Messages already queued keep what was so then.
    pub fn state_approvals(&self, are_off: bool) {
        self.inner.shared.store().state_approvals(Some(are_off));
    }

    /// Says that the session ended its work and waits for its owner, whose devices may then show a
    /// notification. Does nothing unless the server takes it, as with an older server. It is not
    /// kept: without a connection this fails, and nobody is told.
    pub async fn work_finished(&self) -> Result<(), SdkError> {
        self.say_that_it_waits(false).await
    }

    /// Says that the session asked its owner something in a text that the server has, because no
    /// card can hold the question. As [`Client::work_finished`] otherwise.
    pub async fn asked_in_text(&self) -> Result<(), SdkError> {
        self.say_that_it_waits(true).await
    }

    async fn say_that_it_waits(&self, asks: bool) -> Result<(), SdkError> {
        if !self.inner.shared.takes_ends.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.request(request::Body::WorkFinished(WorkFinished { asks }))
            .await
            .map(drop)
    }

    /// The other sessions of the owner that are not archived, for the agent of a session;
    /// `not_found` for everybody else.
    pub async fn other_sessions(&self) -> Result<Vec<OtherSession>, SdkError> {
        let inner = self.inner.clone();
        self.run(async move {
            let session = inner.credentials.fresh().await?;
            inner.auth.other_sessions(&session.access_token).await
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use push_proto::v1::{Capability, Done, Ready, Response, frame::Body, response};

    use super::*;
    use crate::store::bytes;
    use crate::testing::{FakeAuth, FakeGateway, Server, recv, recv_until, send};
    use crate::{Config, MemorySecretStore};

    /// A client on a connection whose Ready lists `capabilities`, and the server side.
    async fn connected(capabilities: Vec<i32>) -> (Client, Server) {
        let auth = FakeAuth::start().await;
        let mut gateway = FakeGateway::start().await;
        let config = Config::new(&auth.url, &gateway.url, ":memory:");
        let (client, _) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
        let signed_in = client.sign_in("a@example.com", "password", "laptop", Platform::Ios);
        signed_in.await.unwrap();
        client.connect().unwrap();
        let mut socket = gateway.next().await;
        recv(&mut socket).await;
        let (user, device) = *auth.identity.lock().unwrap();
        let ready = Ready {
            user_id: bytes(user.0),
            device_id: bytes(device.0),
            heartbeat_ms: 30_000,
            capabilities,
            ..Ready::default()
        };
        send(&mut socket, Body::Ready(ready)).await;
        let wait = client.wait_connected(Duration::from_secs(10));
        wait.await.unwrap();
        (client, socket)
    }

    fn tells_end(body: &Body) -> bool {
        matches!(body, Body::Request(asked)
            if matches!(asked.body, Some(request::Body::WorkFinished(_))))
    }

    /// The server side takes one such request; whether it says that the session asks.
    async fn taken(socket: &mut Server) -> bool {
        let Body::Request(asked) = recv_until(socket, tells_end).await else {
            unreachable!("recv_until returns a request");
        };
        let Some(request::Body::WorkFinished(said)) = asked.body else {
            unreachable!("recv_until returns an end of work");
        };
        let body = Some(response::Body::Done(Done {}));
        let request_id = asked.request_id;
        send(socket, Body::Response(Response { request_id, body })).await;
        said.asks
    }

    #[tokio::test]
    async fn an_end_of_work_and_a_question_go_to_a_server_that_takes_them() {
        let (client, mut socket) = connected(vec![Capability::WorkFinished.into()]).await;

        let (told, asks) = tokio::join!(client.work_finished(), taken(&mut socket));
        told.unwrap();
        assert!(!asks);
        let (told, asks) = tokio::join!(client.asked_in_text(), taken(&mut socket));
        told.unwrap();
        assert!(asks);

        client.close().await.unwrap();
    }

    /// It would refuse the request, so it gets none.
    #[tokio::test]
    async fn an_older_server_hears_nothing_of_an_end_of_work() {
        let (client, mut socket) = connected(Vec::new()).await;

        client.work_finished().await.unwrap();
        client.asked_in_text().await.unwrap();

        let asked = recv_until(&mut socket, tells_end);
        let asked = tokio::time::timeout(Duration::from_millis(300), asked).await;
        assert!(asked.is_err(), "a request");
        client.close().await.unwrap();
    }
}
