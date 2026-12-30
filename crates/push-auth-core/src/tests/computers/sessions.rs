//! The agents of a computer's sessions.

use super::life::{Desk, desk};
use super::*;
use crate::computers::sessions::SessionAgent;

const SID: &str = "0123456789abcdef";

fn numbered(number: usize) -> String {
    format!("session-reference-{number}")
}

impl Desk {
    async fn open(&self, sid: &str) -> Result<SessionAgent, AuthError> {
        let token = session_note(&self.key, sid);
        self.auth.open_session(&token, "Fix the build").await
    }

    async fn register(&self, agent: &SessionAgent) -> Result<Caller, AuthError> {
        self.auth
            .register_device(
                &agent.registration.token,
                Uuid::now_v7(),
                "Session",
                "other",
            )
            .await
            .map(|tokens| caller(&tokens))
    }

    async fn count(&self, query: &str) -> i64 {
        sqlx::query_scalar(query)
            .fetch_one(&self.world.pool)
            .await
            .unwrap()
    }

    async fn execute(&self, statement: &str) {
        sqlx::query(statement)
            .execute(&self.world.pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_session_always_gets_the_same_agent_of_the_owner() {
    let desk = desk().await;
    let first = desk.open(SID).await.unwrap();
    assert!(first.created);
    let again = desk.open(SID).await.unwrap();
    assert!(!again.created);
    assert_eq!(first.user_id, again.user_id);
    let other = desk.open("fedcba9876543210").await.unwrap();
    assert_ne!(first.user_id, other.user_id);

    let profile = desk
        .auth
        .profiles(&[first.user_id])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(profile.kind, "agent");
    assert_eq!(profile.owner_user_id, Some(desk.owner.user_id));
    assert_eq!(profile.display_name, "Fix the build");
    let handle = profile.handle.strip_prefix("s-").unwrap();
    assert_eq!(handle.len(), 8);
    let enrolled = "SELECT count(*) FROM auth.outbox WHERE kind = 'agent.enrolled'";
    assert_eq!(desk.count(enrolled).await, 2);
}

#[tokio::test]
async fn the_reference_of_a_session_is_not_stored() {
    let desk = desk().await;
    desk.open(SID).await.unwrap();
    let stored =
        "SELECT count(*) FROM auth.external_identity WHERE subject LIKE '%0123456789abcdef%'";
    assert_eq!(desk.count(stored).await, 0);
}

#[tokio::test]
async fn calls_for_one_session_at_the_same_time_make_one_agent() {
    let desk = desk().await;
    let (a, b, c) = tokio::join!(desk.open(SID), desk.open(SID), desk.open(SID));
    let opened = [a.unwrap(), b.unwrap(), c.unwrap()];
    assert_eq!(opened.iter().filter(|agent| agent.created).count(), 1);
    assert!(
        opened
            .iter()
            .all(|agent| agent.user_id == opened[0].user_id)
    );
}

#[tokio::test]
async fn a_note_opens_only_its_session_and_only_once() {
    let desk = desk().await;
    let token = session_note(&desk.key, SID);
    desk.auth.open_session(&token, "One").await.unwrap();
    let refused = desk.auth.open_session(&token, "One").await.map(|_| ());
    assert_eq!(refused, Err(AuthError::TokenInvalid));
    let refused = desk
        .auth
        .open_session(&note(&desk.key, "connect"), "One")
        .await;
    assert_eq!(refused.map(|_| ()), Err(AuthError::TokenInvalid));
}

#[tokio::test]
async fn session_agents_do_not_count_as_agents_of_the_person() {
    let desk = desk().await;
    desk.open(SID).await.unwrap();
    let (allowance, _) = desk
        .auth
        .agent_allowance(desk.owner.user_id, None)
        .await
        .unwrap();
    assert_eq!(allowance["agents"], 0);
}

#[tokio::test]
async fn a_person_has_a_most_of_open_and_of_new_sessions() {
    let mut desk = desk().await;
    let limits = ComputerSettings {
        open_sessions: 3,
        new_sessions_per_hour: 4,
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    desk.auth = desk.auth.clone().with_computers(Some(limits));
    for number in 0..3 {
        desk.open(&numbered(number)).await.unwrap();
    }
    let refused = desk.open(&numbered(3)).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::SessionLimit));
    // One that is there already takes no new place.
    desk.open(&numbered(0)).await.unwrap();

    desk.execute("UPDATE auth.session_agent SET archived_at = now()")
        .await;
    desk.open(&numbered(3)).await.unwrap();
    let refused = desk.open(&numbered(4)).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::SessionLimit));
    desk.execute("UPDATE auth.session_agent SET created_at = now() - interval '1 hour'")
        .await;
    desk.open(&numbered(4)).await.unwrap();
}

#[tokio::test]
async fn an_archived_session_comes_back_with_its_agent() {
    let desk = desk().await;
    let first = desk.open(SID).await.unwrap();
    desk.execute("UPDATE auth.session_agent SET archived_at = now()")
        .await;
    let again = desk.open(SID).await.unwrap();
    assert_eq!((again.user_id, again.created), (first.user_id, false));
    let archived = "SELECT count(*) FROM auth.session_agent WHERE archived_at IS NOT NULL";
    assert_eq!(desk.count(archived).await, 0);
}

#[tokio::test]
async fn opening_a_session_counts_as_use_of_the_computer() {
    let desk = desk().await;
    desk.leave_unused(89).await;
    desk.open(SID).await.unwrap();
    let used =
        "SELECT count(*) FROM auth.computer WHERE last_used_at > now() - interval '1 minute'";
    assert_eq!(desk.count(used).await, 1);
}

#[tokio::test]
async fn a_computer_that_is_over_opens_no_session_and_says_why() {
    let desk = desk().await;
    desk.stay_away(30).await;
    let refused = desk.open(SID).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::OwnerSignInNeeded));
    desk.stay_away(0).await;
    desk.leave_unused(90).await;
    let refused = desk.open(SID).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::ComputerExpired));
    desk.reconnect().await;
    desk.execute("UPDATE auth.user_account SET disabled_at = now()")
        .await;
    let refused = desk.open(SID).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::SignInNotPermitted));
    desk.execute("UPDATE auth.user_account SET disabled_at = NULL")
        .await;
    desk.disconnect_itself().await.unwrap();
    let refused = desk.open(SID).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::ComputerDisconnected));
}

#[tokio::test]
async fn the_end_of_a_computer_signs_out_its_sessions() {
    let desk = desk().await;
    let agent = desk.open(SID).await.unwrap();
    let device = desk.register(&agent).await.unwrap();
    let late = desk.open(SID).await.unwrap();
    desk.auth
        .disconnect_computer(desk.owner, desk.computer)
        .await
        .unwrap();

    let revoked = format!(
        "SELECT count(*) FROM auth.outbox WHERE kind = 'device.revoked' \
         AND payload->>'device_id' = '{}'",
        device.device_id
    );
    assert_eq!(desk.count(&revoked).await, 1);
    // A registration token from before the end is worth nothing.
    assert_eq!(desk.register(&late).await, Err(AuthError::Unauthorized));

    desk.reconnect().await;
    let back = desk.open(SID).await.unwrap();
    assert_eq!((back.user_id, back.created), (agent.user_id, false));
    desk.register(&back).await.unwrap();
}

#[tokio::test]
async fn another_owner_of_the_key_gets_other_agents() {
    let desk = desk().await;
    let theirs = desk.open(SID).await.unwrap();
    desk.disconnect_itself().await.unwrap();
    let other = person(&desk.world, &desk.auth, "other").await;
    let code = grant(&desk.auth, other, &desk.key).await;
    connect(&desk.auth, &desk.key, &code).await.unwrap();
    let mine = desk.open(SID).await.unwrap();
    assert!(mine.created);
    assert_ne!(mine.user_id, theirs.user_id);
}

#[tokio::test]
async fn a_deleted_session_agent_stays_deleted_and_the_session_gets_a_new_one() {
    let desk = desk().await;
    let first = desk.open(SID).await.unwrap();
    desk.auth
        .change_agent(desk.owner, first.user_id, None, None, true)
        .await
        .unwrap();
    assert_eq!(desk.register(&first).await, Err(AuthError::Unauthorized));
    let next = desk.open(SID).await.unwrap();
    assert!(next.created);
    assert_ne!(next.user_id, first.user_id);
}
