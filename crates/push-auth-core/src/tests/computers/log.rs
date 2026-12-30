//! What the security log says about computers, and what it never says.

use super::super::{capture_logs, captured_logs, security_events};
use super::*;

/// The events about this computer, in order.
fn events_of(computer: Uuid) -> Vec<String> {
    let id = computer.to_string();
    security_events()
        .iter()
        .filter(|event| event["computer_id"] == id.as_str())
        .map(|event| event["event"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_log_names_what_happened_and_holds_no_secret() {
    capture_logs();
    let (world, auth) = computer_world().await;
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = grant(&auth, owner, &key).await;
    let token = note(&key, "connect");
    let proof = || ConnectProof::Granted {
        code: &code,
        verifier: VERIFIER,
    };
    let computer = auth.connect_computer(&token, proof()).await.unwrap();
    auth.connect_computer(&token, proof()).await.unwrap_err();
    let sid = "0123456789abcdef-secret";
    let session = session_note(&key, sid);
    let opened = auth.open_session(&session, "Fix").await.unwrap();
    auth.open_session(&session_note(&key, sid), "Fix")
        .await
        .unwrap();
    auth.disconnect_computer(owner, computer).await.unwrap();

    let code_again = grant(&auth, owner, &key).await;
    connect(&auth, &key, &code_again).await.unwrap();
    sqlx::query("UPDATE auth.computer SET last_used_at = now() - interval '91 days'")
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(auth.end_unused_computers().await, Ok(1));

    assert_eq!(
        events_of(computer),
        [
            "auth.computer.connected",
            "auth.session_agent.created",
            "auth.computer.disconnected",
            "auth.computer.connected",
            "auth.computer.expired",
        ]
    );
    let refusals = security_events();
    assert!(
        refusals.iter().any(|event| {
            event["event"] == "auth.computer.refused" && event["reason"] == "replay"
        })
    );
    let log = captured_logs();
    let signature = token.rsplit('.').next().unwrap();
    let registration = opened.registration.token.as_str();
    let secrets = [&code, &code_again, signature, sid, registration];
    for secret in secrets {
        assert!(!log.contains(secret), "a secret is in the log");
    }
}
