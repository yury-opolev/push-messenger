//! The agents of a computer's sessions.

use std::sync::Arc;

use super::life::{Desk, desk};
use super::list::Fixed;
use super::*;
use crate::computers::sessions::SessionAgent;
use crate::devices::Tokens;

const SID: &str = "0123456789abcdef";

fn numbered(number: usize) -> String {
    format!("session-reference-{number}")
}

impl Desk {
    pub(super) async fn open(&self, sid: &str) -> Result<SessionAgent, AuthError> {
        let token = session_note(&self.key, sid);
        self.auth.open_session(&token, "Fix the build").await
    }

    async fn register(&self, agent: &SessionAgent) -> Result<Caller, AuthError> {
        self.sign_in(agent).await.map(|tokens| caller(&tokens))
    }

    pub(super) async fn sign_in(&self, agent: &SessionAgent) -> Result<Tokens, AuthError> {
        self.auth
            .register_device(
                &agent.registration.token,
                Uuid::now_v7(),
                "Session",
                "other",
            )
            .await
    }

    async fn listed_agents(&self) -> Vec<Uuid> {
        let (agents, _) = self.auth.owned_agents(self.owner).await.unwrap();
        let id = |agent: &serde_json::Value| agent["user_id"].as_str().unwrap().parse().unwrap();
        agents.iter().map(id).collect()
    }

    /// Whether the devices of all agents are signed out, with an event for each.
    async fn is_signed_out(&self) -> bool {
        let live = "SELECT count(*) FROM auth.device d JOIN auth.user_account a USING (user_id) \
             WHERE a.kind = 'agent' AND d.revoked_at IS NULL";
        let told = "SELECT count(*) FROM auth.outbox WHERE kind = 'device.revoked'";
        self.count(live).await == 0 && self.count(told).await > 0
    }

    async fn count(&self, query: &str) -> i64 {
        sqlx::query_scalar(query)
            .fetch_one(&self.world.pool)
            .await
            .unwrap()
    }

    pub(super) async fn execute(&self, statement: &str) {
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
    // Nobody can tell which are connected, and they all were here a moment ago.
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

/// Sets when the sessions were here last, the first one the longest ago.
async fn were_here(desk: &Desk, sessions: &[Uuid], minutes: [i32; 3]) {
    for (session, minutes) in sessions.iter().zip(minutes) {
        let here = "UPDATE auth.session_agent SET woken_at = now() - make_interval(mins => $2), \
                    created_at = now() - make_interval(mins => $2) WHERE user_id = $1";
        let here = sqlx::query(here).bind(session).bind(minutes);
        here.execute(&desk.world.pool).await.unwrap();
    }
}

#[tokio::test]
async fn a_new_session_takes_the_place_of_the_one_that_is_offline_longest() {
    let mut desk = desk().await;
    let limits = ComputerSettings {
        open_sessions: 3,
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    desk.auth = desk.auth.clone().with_computers(Some(limits));
    let mut sessions = Vec::new();
    for number in 0..3 {
        sessions.push(desk.open(&numbered(number)).await.unwrap().user_id);
    }
    were_here(&desk, &sessions, [300, 200, 100]).await;
    let base = desk.auth.clone();
    let connected = |ids: &[Uuid]| Arc::new(Fixed(Some(ids.to_vec())));
    for kind in ["session.archived", "computers.changed"] {
        desk.taken(kind).await;
    }

    // All are online: nothing makes room.
    desk.auth = base.clone().with_places(connected(&sessions));
    let refused = desk.open(&numbered(3)).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::SessionLimit));

    // The first is online, so the second one goes.
    desk.auth = base.clone().with_places(connected(&sessions[..1]));
    desk.open(&numbered(3)).await.unwrap();
    let archived = "SELECT user_id FROM auth.session_agent WHERE archived_at IS NOT NULL";
    let archived = sqlx::query_scalar::<_, Uuid>(archived);
    let archived = archived.fetch_all(&desk.world.pool).await.unwrap();
    assert_eq!(archived, [sessions[1]]);
    let events = desk.taken("session.archived").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["user_id"], json!(sessions[1]));
    assert!(!desk.taken("computers.changed").await.is_empty());

    // Its chat and its agent are there when it comes back. Then the third one goes.
    let back = desk.open(&numbered(1)).await.unwrap();
    assert_eq!((back.user_id, back.created), (sessions[1], false));
    let open = "SELECT count(*) FROM auth.session_agent WHERE archived_at IS NULL";
    assert_eq!(desk.count(open).await, 3);

    // A session that just asked for its agent is on its way.
    desk.auth = base.with_places(connected(&sessions[..1]));
    let refused = desk.open(&numbered(4)).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::SessionLimit));
}

/// Without an answer about who is connected, only a session that missed its renewal is offline.
#[tokio::test]
async fn without_an_answer_only_a_session_that_is_long_gone_makes_room() {
    let mut desk = desk().await;
    let limits = ComputerSettings {
        open_sessions: 3,
        ..ComputerSettings::for_audience(AUDIENCE)
    };
    let auth = desk.auth.clone().with_computers(Some(limits));
    desk.auth = auth.with_places(Arc::new(Fixed(None)));
    let mut sessions = Vec::new();
    for number in 0..3 {
        sessions.push(desk.open(&numbered(number)).await.unwrap().user_id);
    }
    were_here(&desk, &sessions, [30, 20, 10]).await;
    let refused = desk.open(&numbered(3)).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::SessionLimit));
    were_here(&desk, &sessions, [60, 20, 10]).await;
    desk.open(&numbered(3)).await.unwrap();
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
async fn the_events_of_a_session_agent_name_its_owner_and_computer() {
    let desk = desk().await;
    let agent = desk.open(SID).await.unwrap();
    let device = desk.register(&agent).await.unwrap();
    let events: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT kind, payload FROM auth.outbox WHERE payload->>'user_id' = $1 ORDER BY event_id",
    )
    .bind(agent.user_id.to_string())
    .fetch_all(&desk.world.pool)
    .await
    .unwrap();
    let (owner, computer) = (desk.owner.user_id, desk.computer);
    let enrolled =
        json!({"user_id": agent.user_id, "owner_user_id": owner, "computer_id": computer});
    let mut registered = enrolled.clone();
    registered["device_id"] = json!(device.device_id);
    assert_eq!(
        events,
        [
            ("agent.enrolled".to_owned(), enrolled),
            ("device.registered".to_owned(), registered)
        ]
    );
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

#[tokio::test]
async fn a_refresh_works_only_while_the_computer_may_be_used() {
    let desk = desk().await;
    let agent = desk.open(SID).await.unwrap();
    let tokens = desk.sign_in(&agent).await.unwrap();
    let tokens = desk.auth.refresh(&tokens.refresh_token).await.unwrap();

    desk.stay_away(30).await;
    let refused = desk.auth.refresh(&tokens.refresh_token).await;
    assert_eq!(refused, Err(AuthError::OwnerSignInNeeded));
    assert!(desk.is_signed_out().await);

    desk.stay_away(0).await;
    let tokens = desk.sign_in(&desk.open(SID).await.unwrap()).await.unwrap();
    let mut off = desk.auth.clone().with_computers(None);
    let refused = off.refresh(&tokens.refresh_token).await;
    assert_eq!(refused, Err(AuthError::SignInNotPermitted));
    off = desk.auth.clone();
    let tokens = desk.sign_in(&desk.open(SID).await.unwrap()).await.unwrap();
    desk.leave_unused(90).await;
    let refused = off.refresh(&tokens.refresh_token).await;
    assert_eq!(refused, Err(AuthError::ComputerExpired));
}

#[tokio::test]
async fn a_look_signs_out_the_sessions_of_an_owner_who_stays_away() {
    let desk = desk().await;
    desk.sign_in(&desk.open(SID).await.unwrap()).await.unwrap();
    assert_eq!(desk.auth.sign_out_stale_sessions().await, Ok(0));
    desk.stay_away(30).await;
    assert_eq!(desk.auth.sign_out_stale_sessions().await, Ok(1));
    assert!(desk.is_signed_out().await);
    assert_eq!(desk.auth.sign_out_stale_sessions().await, Ok(0));
}

#[tokio::test]
async fn disabling_the_owner_signs_out_the_sessions_at_once() {
    let desk = desk().await;
    desk.sign_in(&desk.open(SID).await.unwrap()).await.unwrap();
    desk.auth.disable_person(desk.owner.user_id).await.unwrap();
    assert!(desk.is_signed_out().await);
}

#[tokio::test]
async fn the_list_says_how_many_sessions_a_computer_has() {
    let desk = desk().await;
    assert_eq!(desk.listed().await[0].sessions, 0);
    let gone = desk.open(&numbered(0)).await.unwrap();
    desk.open(&numbered(1)).await.unwrap();
    desk.open(&numbered(2)).await.unwrap();
    assert_eq!(desk.listed().await[0].sessions, 3);
    desk.auth
        .change_agent(desk.owner, gone.user_id, None, None, true)
        .await
        .unwrap();
    assert_eq!(desk.listed().await[0].sessions, 2);
    desk.execute("UPDATE auth.session_agent SET archived_at = now()")
        .await;
    assert_eq!(desk.listed().await[0].sessions, 0);
}

#[tokio::test]
async fn seven_days_offline_archive_a_session() {
    let desk = desk().await;
    let never_used = desk.open(&numbered(0)).await.unwrap();
    let agent = desk.open(&numbered(1)).await.unwrap();
    desk.sign_in(&agent).await.unwrap();
    let age =
        "UPDATE auth.session_agent SET woken_at = NULL, created_at = now() - interval '8 days'";
    desk.execute(age).await;
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(1));
    assert_eq!(desk.listed_agents().await, [agent.user_id]);

    let seen = "UPDATE auth.device SET last_seen_at = now() - interval '6 days 23 hours'";
    desk.execute(seen).await;
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(0));
    let seen = "UPDATE auth.device SET last_seen_at = now() - interval '7 days'";
    desk.execute(seen).await;
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(1));
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(0));
    assert!(desk.listed_agents().await.is_empty());

    // It comes back when the session does, and the owner can delete it all the same.
    desk.open(&numbered(1)).await.unwrap();
    assert_eq!(desk.listed_agents().await, [agent.user_id]);
    desk.auth
        .change_agent(desk.owner, never_used.user_id, None, None, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_owner_lists_session_agents_with_their_computer() {
    let desk = desk().await;
    let agent = desk.open(SID).await.unwrap();
    let (agents, _) = desk.auth.owned_agents(desk.owner).await.unwrap();
    assert_eq!(agents[0]["user_id"], json!(agent.user_id));
    assert_eq!(agents[0]["state"], "active");
    assert_eq!(agents[0]["credential"], "session");
    assert_eq!(agents[0]["computer_id"], json!(desk.computer));
    assert_eq!(agents[0]["computer_name"], "Desk");
    assert_eq!(agents[0]["key_thumbprint"], json!(null));
}

#[tokio::test]
async fn a_new_device_replaces_those_that_are_long_gone_but_no_live_one() {
    let desk = desk().await;
    let agent = desk.open(SID).await.unwrap();
    let gone = desk.register(&agent).await.unwrap();
    desk.execute("UPDATE auth.device SET last_seen_at = now() - interval '36 minutes'")
        .await;
    let live = desk.register(&agent).await.unwrap();
    let active = "SELECT count(*) FROM auth.device d JOIN auth.user_account a USING (user_id) \
         WHERE a.kind = 'agent' AND d.revoked_at IS NULL";
    assert_eq!(desk.count(active).await, 1);
    let told = format!(
        "SELECT count(*) FROM auth.outbox WHERE kind = 'device.revoked' \
         AND payload->>'device_id' = '{}'",
        gone.device_id
    );
    assert_eq!(desk.count(&told).await, 1);

    // One that is connected renews within 30 minutes, so it is never that old.
    let seen = format!(
        "UPDATE auth.device SET last_seen_at = now() - interval '31 minutes' \
         WHERE device_id = '{}'",
        live.device_id
    );
    desk.execute(&seen).await;
    desk.register(&agent).await.unwrap();
    assert_eq!(desk.count(active).await, 2);
    // The devices of the owner are none of its business.
    let owners = "SELECT count(*) FROM auth.device d JOIN auth.user_account a USING (user_id) \
         WHERE a.kind = 'user' AND d.revoked_at IS NOT NULL";
    assert_eq!(desk.count(owners).await, 0);
}

#[tokio::test]
async fn the_owner_is_told_of_every_change_and_of_nothing_else() {
    let desk = desk().await;
    let told = async || {
        let sent = "SELECT count(*) FROM auth.outbox WHERE kind = 'computers.changed'";
        let count = desk.count(sent).await;
        desk.execute("DELETE FROM auth.outbox").await;
        count
    };
    assert_eq!(told().await, 1, "connected");
    let agent = desk.open(SID).await.unwrap().user_id;
    assert_eq!(told().await, 1, "a new session");
    desk.open(SID).await.unwrap();
    assert_eq!(told().await, 0, "the same session again");
    let auth = &desk.auth;
    let rename = auth.change_agent(desk.owner, agent, None, Some("Tests"), false);
    rename.await.unwrap();
    assert_eq!(told().await, 1, "another name");
    let itself = Caller {
        user_id: agent,
        device_id: Uuid::now_v7(),
    };
    auth.set_display_name(itself, "Cart").await.unwrap();
    assert_eq!(told().await, 1, "a name of its own");
    auth.set_display_name(itself, "Cart").await.unwrap();
    assert_eq!(told().await, 0, "the name that it has");
    auth.set_display_name(desk.owner, "Ann").await.unwrap();
    assert_eq!(told().await, 0, "the owner's own name");
    desk.execute(
        "UPDATE auth.session_agent SET woken_at = NULL, created_at = now() - interval '7 days'",
    )
    .await;
    auth.archive_idle_sessions().await.unwrap();
    assert_eq!(told().await, 1, "archived");
    desk.open(SID).await.unwrap();
    assert_eq!(told().await, 1, "back from the archive");
    let delete = auth.change_agent(desk.owner, agent, None, None, true);
    delete.await.unwrap();
    assert_eq!(told().await, 1, "deleted");
    let rename = auth.rename_computer(desk.owner, desk.computer, "Attic");
    rename.await.unwrap();
    assert_eq!(told().await, 1, "the computer's name");
    desk.leave_unused(90).await;
    auth.end_unused_computers().await.unwrap();
    assert_eq!(told().await, 1, "expired");
    desk.reconnect().await;
    desk.disconnect_itself().await.unwrap();
    assert_eq!(told().await, 2, "connected and gone");
}

/// message-svc, as far as it knows which sessions got a message.
#[derive(Debug)]
struct Written(Result<Vec<Uuid>, AuthError>);

#[async_trait::async_trait]
impl crate::Directory for Written {
    async fn visible_users(&self, _: Uuid, _: &[Uuid]) -> Result<Vec<Uuid>, AuthError> {
        Ok(Vec::new())
    }

    async fn written_since(
        &self,
        _: Uuid,
        peers: &[(Uuid, chrono::DateTime<chrono::Utc>)],
    ) -> Result<Vec<Uuid>, AuthError> {
        let written = self.0.clone()?;
        let asked = peers.iter().map(|(peer, _)| *peer);
        Ok(asked.filter(|peer| written.contains(peer)).collect())
    }
}

#[tokio::test]
async fn a_message_of_the_owner_brings_an_archived_session_back() {
    let desk = desk().await;
    let first = desk.open(&numbered(0)).await.unwrap().user_id;
    desk.open(&numbered(1)).await.unwrap();
    desk.execute(
        "UPDATE auth.session_agent SET woken_at = NULL, created_at = now() - interval '7 days'",
    )
    .await;
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(2));
    let hidden = "SELECT count(*) FROM auth.outbox WHERE kind = 'session.archived' \
         AND (payload->>'archived')::boolean";
    assert_eq!(desk.count(hidden).await, 2);

    let owner = desk.owner.user_id;
    desk.auth
        .wake_sessions(&Written(Err(AuthError::Unavailable)), owner)
        .await;
    assert!(desk.listed_agents().await.is_empty());
    let written = Written(Ok(vec![first, owner]));
    desk.auth.wake_sessions(&written, owner).await;
    assert_eq!(desk.listed_agents().await, [first]);
    // The program is still offline, but the seven days start again.
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(0));

    desk.open(&numbered(1)).await.unwrap();
    let shown = "SELECT count(*) FROM auth.outbox WHERE kind = 'session.archived' \
         AND NOT (payload->>'archived')::boolean";
    assert_eq!(desk.count(shown).await, 1);
}

#[tokio::test]
async fn a_session_that_is_back_is_not_in_the_archive() {
    let desk = desk().await;
    let agent = desk.open(SID).await.unwrap();
    let tokens = desk.sign_in(&agent).await.unwrap();
    let long_ago = async || {
        desk.execute(
            "UPDATE auth.session_agent SET created_at = now() - interval '8 days', woken_at = NULL",
        )
        .await;
        desk.execute("UPDATE auth.device SET last_seen_at = now() - interval '8 days'")
            .await;
    };
    let sent_back = "SELECT count(*) FROM auth.outbox WHERE kind = 'session.archived' \
         AND NOT (payload->>'archived')::boolean";

    // The sweep between the sign-in of the session and that of its device archives nothing.
    long_ago().await;
    let again = desk.open(SID).await.unwrap();
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(0));

    // A program with an older registration token, or with a refresh token, brings it back too.
    long_ago().await;
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(1));
    desk.auth.refresh(&tokens.refresh_token).await.unwrap();
    assert_eq!(desk.listed_agents().await, [agent.user_id]);
    assert_eq!(desk.count(sent_back).await, 1);
    long_ago().await;
    assert_eq!(desk.auth.archive_idle_sessions().await, Ok(1));
    desk.sign_in(&again).await.unwrap();
    assert_eq!(desk.listed_agents().await, [agent.user_id]);
    assert_eq!(desk.count(sent_back).await, 2);
}
