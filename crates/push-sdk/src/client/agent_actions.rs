//! Agent action records (docs/audit-trail.md): what the server offers and the batch that
//! sends them, and the ids that tie a send to an agent turn.

use push_domain::SendCorrelation;
use push_proto::v1::response;

use super::Client;
use super::requests::unexpected;
use crate::SdkError;
use crate::agent_actions::{AgentActionsOffer, RecordBatch, not_available};

impl Client {
    /// What the serving connection accepts of agent actions: `None` unless the app set
    /// [`Config::agent_actions`](crate::Config::agent_actions), the server records agent
    /// actions for this user and a connection is up. Check it again after each reconnect:
    /// an offer is per connection.
    pub fn agent_actions(&self) -> Option<AgentActionsOffer> {
        self.inner.shared.agent_actions.get()
    }

    /// Sends a batch of agent actions to be recorded. The batch is not kept: the caller
    /// sends it again, with the same `batch_id`, until it is answered, and the server
    /// records it once. Without an offer it fails with `not_available` and sends nothing.
    /// The server answers `not_allowed` for a user that is not an agent, and
    /// `not_available` while audit is off or leaves agent actions out. An answer of
    /// `invalid` names the problem and is not worth sending again.
    pub async fn record_agent_actions(&self, batch: RecordBatch) -> Result<(), SdkError> {
        if self.agent_actions().is_none() {
            return Err(not_available());
        }
        match self.request(batch.into_request()?).await? {
            response::Body::Done(_) => Ok(()),
            _ => Err(unexpected()),
        }
    }

    /// The ids that the messages queued from now on carry, until changed, so the audit
    /// trail ties them to the agent turn behind them. `None` stops it. Messages already
    /// queued keep their ids, also across a restart. Edits and deletes carry none.
    pub fn set_correlation(&self, correlation: Option<SendCorrelation>) {
        self.inner.shared.store().set_correlation(correlation);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use push_proto::v1::{
        AgentAction, AgentToolCall, AgentTurn, AgentTurnPhase, ClientVersions, ErrorCode,
    };
    use uuid::Uuid;

    use super::*;
    use crate::agent_actions::agent_action;
    use crate::testing::{AutoGateway, FakeAuth};
    use crate::{Config, Events, MemorySecretStore, Platform};

    async fn fakes() -> (FakeAuth, AutoGateway) {
        let auth = FakeAuth::start().await;
        let gateway = AutoGateway::start(auth.identity.clone()).await;
        (auth, gateway)
    }

    /// A connected client of the fakes, asking for agent actions or not.
    async fn bridge(auth: &FakeAuth, gateway: &AutoGateway, asking: bool) -> (Client, Events) {
        let config = Config {
            request_timeout: Duration::from_secs(5),
            agent_actions: asking,
            ..Config::new(&auth.url, &gateway.url, ":memory:")
        };
        let (client, events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
        let signed_in = client.sign_in("a@example.com", "password", "phone", Platform::Ios);
        signed_in.await.unwrap();
        client.connect().unwrap();
        let connected = client.wait_connected(Duration::from_secs(10));
        connected.await.unwrap();
        (client, events)
    }

    fn batch() -> RecordBatch {
        let turn = AgentTurn {
            phase: AgentTurnPhase::Started.into(),
            ..AgentTurn::default()
        };
        RecordBatch {
            batch_id: Uuid::now_v7(),
            actions: vec![AgentAction {
                event: Some(agent_action::Event::Turn(turn)),
                ..AgentAction::default()
            }],
            versions: Some(ClientVersions {
                bridge: "1.2.3".into(),
                ..ClientVersions::default()
            }),
            dropped: 3,
        }
    }

    #[tokio::test]
    async fn the_offer_needs_the_option_and_a_server_that_records_agent_actions() {
        let (auth, gateway) = fakes().await;
        gateway.agent_actions_on(true);
        let (asking, _events) = bridge(&auth, &gateway, true).await;
        let (silent, _events) = bridge(&auth, &gateway, false).await;
        let (auth_off, gateway_off) = fakes().await;
        let (off, _events) = bridge(&auth_off, &gateway_off, true).await;

        assert_eq!(
            asking.agent_actions(),
            Some(AgentActionsOffer { arguments: true })
        );
        assert_eq!(silent.agent_actions(), None);
        assert_eq!(off.agent_actions(), None);
    }

    #[tokio::test]
    async fn a_batch_reaches_the_server_as_it_was_built() {
        let (auth, gateway) = fakes().await;
        gateway.agent_actions_on(false);
        let (client, _events) = bridge(&auth, &gateway, true).await;
        assert_eq!(
            client.agent_actions(),
            Some(AgentActionsOffer { arguments: false })
        );
        let batch = batch();

        client.record_agent_actions(batch.clone()).await.unwrap();

        let received = gateway.agent_batches();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].batch_id, batch.batch_id.as_bytes());
        assert_eq!(received[0].actions, batch.actions);
        assert_eq!(received[0].dropped, 3);
        assert_eq!(received[0].versions.as_ref().unwrap().bridge, "1.2.3");
    }

    #[tokio::test]
    async fn a_batch_without_an_offer_sends_nothing() {
        let (auth, gateway) = fakes().await;
        gateway.agent_actions_on(true);
        let (client, _events) = bridge(&auth, &gateway, false).await;

        let refused = client.record_agent_actions(batch()).await.unwrap_err();

        assert_eq!(refused.code(), "not_available");
        assert!(gateway.agent_batches().is_empty());
    }

    #[tokio::test]
    async fn the_refusals_of_the_server_keep_their_codes() {
        let (auth, gateway) = fakes().await;
        gateway.agent_actions_on(true);
        let (client, _events) = bridge(&auth, &gateway, true).await;
        let mut codes = Vec::new();

        for refusal in [
            ErrorCode::NotAllowed,
            ErrorCode::NotAvailable,
            ErrorCode::Invalid,
        ] {
            gateway.agent_actions_refuse(Some(refusal));
            let refused = client.record_agent_actions(batch()).await.unwrap_err();
            codes.push((refused.code().to_owned(), refused.is_retryable()));
        }

        let expected = [
            ("not_allowed", false),
            ("not_available", false),
            ("invalid", false),
        ];
        assert_eq!(
            codes,
            expected.map(|(code, retry)| (code.to_owned(), retry))
        );
        assert!(gateway.agent_batches().is_empty());
    }

    #[tokio::test]
    async fn a_batch_over_a_frame_is_refused_before_it_is_sent_so_the_caller_splits_it() {
        let (auth, gateway) = fakes().await;
        gateway.agent_actions_on(true);
        let (client, _events) = bridge(&auth, &gateway, true).await;
        let arguments = format!(r#"{{"text":"{}"}}"#, "a".repeat(4096));
        let call = AgentToolCall {
            action: "send_message".into(),
            arguments_json: arguments,
            ..AgentToolCall::default()
        };
        let action = AgentAction {
            event: Some(agent_action::Event::ToolCall(call)),
            ..AgentAction::default()
        };
        let too_big = RecordBatch {
            actions: vec![action.clone(); 100],
            ..batch()
        };
        let halves = |part: &[AgentAction]| RecordBatch {
            actions: part.to_vec(),
            ..batch()
        };

        let refused = client
            .record_agent_actions(too_big.clone())
            .await
            .unwrap_err();

        assert_eq!(refused.code(), "invalid");
        assert!(!refused.is_retryable());
        assert!(gateway.agent_batches().is_empty());
        for part in too_big.actions.chunks(25) {
            client.record_agent_actions(halves(part)).await.unwrap();
        }
        assert_eq!(gateway.agent_batches().len(), 4);
        assert_eq!(
            client.agent_actions().map(|offer| offer.arguments),
            Some(true)
        );
    }
}
