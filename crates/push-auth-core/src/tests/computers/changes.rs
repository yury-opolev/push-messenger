//! What others learn about a computer: the event for the audit trail, and the email about a new
//! one.

use serde_json::Value;

use super::life::{Desk, desk};
use super::*;

impl Desk {
    /// The payloads of the waiting events of this kind, oldest first. They are gone then.
    pub(super) async fn taken(&self, kind: &str) -> Vec<Value> {
        let events: Vec<Value> =
            sqlx::query_scalar("SELECT payload FROM auth.outbox WHERE kind = $1 ORDER BY event_id")
                .bind(kind)
                .fetch_all(&self.world.pool)
                .await
                .unwrap();
        sqlx::query("DELETE FROM auth.outbox WHERE kind = $1")
            .bind(kind)
            .execute(&self.world.pool)
            .await
            .unwrap();
        events
    }

    /// The only change since the last look, without what is the same in each.
    async fn change(&self) -> Value {
        let mut events = self.taken("computer.changed").await;
        assert_eq!(events.len(), 1, "{events:?}");
        let mut event = events.remove(0);
        assert_eq!(event["user_id"], json!(self.owner.user_id));
        assert_eq!(event["computer_id"], json!(self.computer));
        assert_eq!(event["key_thumbprint"], json!(self.key.thumbprint()));
        assert!(event["changed_at"].as_i64().unwrap() > 1_700_000_000_000_000);
        let fields = event.as_object_mut().unwrap();
        for same in ["user_id", "computer_id", "key_thumbprint", "changed_at"] {
            fields.remove(same);
        }
        event
    }

    async fn type_code(&self) {
        let code = self.auth.computer_enrollment_code(self.owner).await;
        let used = type_code(&self.auth, &self.key, &code.unwrap().code, "Attic").await;
        assert_eq!(used, AuthError::ApprovalNeeded);
        self.auth
            .approve_computer(self.owner, self.computer, &self.key.thumbprint())
            .await
            .unwrap();
    }
}

fn connected(name: &str, by: &str, is_new: bool) -> Value {
    json!({"change": "connected", "connected_by": by, "is_new": is_new, "name": name})
}

fn ended(name: &str, by: &str) -> Value {
    json!({"change": "ended", "ended_by": by, "name": name})
}

#[tokio::test]
async fn each_change_is_one_event_with_its_way_or_who_ended_it() {
    let desk = desk().await;
    assert_eq!(desk.change().await, connected("Desk", "browser", true));
    let auth = &desk.auth;
    auth.rename_computer(desk.owner, desk.computer, "Attic")
        .await
        .unwrap();
    let renamed = json!({"change": "renamed", "name": "Attic"});
    assert_eq!(desk.change().await, renamed);
    // The typed code alone changes nothing: `change` finds one event, that of the approval.
    desk.type_code().await;
    assert_eq!(desk.change().await, connected("Attic", "code", false));
    auth.disconnect_computer(desk.owner, desk.computer)
        .await
        .unwrap();
    assert_eq!(desk.change().await, ended("Attic", "owner"));
    desk.reconnect().await;
    assert_eq!(desk.change().await, connected("Desk", "browser", true));
    desk.disconnect_itself().await.unwrap();
    assert_eq!(desk.change().await, ended("Desk", "computer"));
    desk.reconnect().await;
    desk.change().await;
    desk.leave_unused(90).await;
    auth.end_unused_computers().await.unwrap();
    assert_eq!(desk.change().await, ended("Desk", "time"));

    // What was refused changed nothing.
    desk.disconnect_itself().await.unwrap_err();
    let other = person(&desk.world, auth, "other").await;
    let refused = auth.rename_computer(other, desk.computer, "Mine").await;
    refused.unwrap_err();
    assert!(desk.taken("computer.changed").await.is_empty());
}

#[tokio::test]
async fn an_email_tells_the_owner_of_each_new_computer_and_of_no_other_change() {
    let desk = desk().await;
    let notices = async || {
        let sent = desk.taken("email.send").await;
        let mut notices: Vec<Value> = sent
            .into_iter()
            .filter(|email| email["template"] == "computer_connected")
            .collect();
        assert!(
            notices
                .iter()
                .all(|email| email["to"] == "owner@example.com")
        );
        notices
            .iter_mut()
            .map(|email| email["params"].take())
            .collect::<Vec<_>>()
    };
    let by_browser = json!({"name": "Desk", "connected_by": "browser"});
    assert_eq!(notices().await, [by_browser]);
    desk.reconnect().await;
    let rename = desk.auth.rename_computer(desk.owner, desk.computer, "Desk");
    rename.await.unwrap();
    desk.disconnect_itself().await.unwrap();
    assert!(notices().await.is_empty());

    desk.type_code().await;
    let by_code = json!({"name": "Attic", "connected_by": "code"});
    assert_eq!(notices().await, [by_code]);

    // A person who signs in elsewhere has no address here.
    desk.disconnect_itself().await.unwrap();
    let without = "UPDATE auth.user_account SET email = NULL, password_hash = NULL \
         WHERE user_id = $1";
    let gone = sqlx::query(without)
        .bind(desk.owner.user_id)
        .execute(&desk.world.pool)
        .await;
    gone.unwrap();
    desk.reconnect().await;
    assert!(notices().await.is_empty());
    assert!(desk.auth.computers_of(desk.owner).await.unwrap()[0].is_new);
}

#[tokio::test]
async fn no_event_holds_a_code_or_a_token() {
    let desk = desk().await;
    let code = grant(&desk.auth, desk.owner, &desk.key).await;
    let token = note(&desk.key, "connect");
    let proof = ConnectProof::Granted {
        code: &code,
        verifier: VERIFIER,
    };
    desk.auth.connect_computer(&token, proof).await.unwrap();
    let events: String = sqlx::query_scalar(
        "SELECT string_agg(payload::text, ' ') FROM auth.outbox WHERE kind = 'computer.changed'",
    )
    .fetch_one(&desk.world.pool)
    .await
    .unwrap();
    for secret in [code.as_str(), VERIFIER, token.rsplit('.').next().unwrap()] {
        assert!(!events.contains(secret), "a secret is in an event");
    }
}
