//! One-time invitations in a real PostgreSQL (Docker must be running): what is stored, who
//! may claim a code, and what happens when two ask for the same one at once.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::task::JoinSet;
use uuid::Uuid;

use super::{Offer, World, capture_logs, captured_logs, entra_user, world};
use crate::error::AuthError;
use crate::invitations::{
    InvitationRequest, InvitationState, MAX_CODE_CHARS, MAX_LISTED, NewInvitation,
    claim_invitation, read_invitation_request, revoke_waiting_by,
};
use crate::tokens::refresh_hash;

/// How long a second claim is watched to see that it waits for the first.
const WATCHED: Duration = Duration::from_millis(300);

impl World {
    /// A waiting invitation the operator made.
    pub(super) async fn invitation(&self) -> NewInvitation {
        self.invitation_by(None).await
    }

    /// A waiting invitation `created_by` made, who is an admin from now on.
    pub(super) async fn invitation_by(&self, created_by: Option<Uuid>) -> NewInvitation {
        if let Some(admin) = created_by {
            self.auth.set_admin_flag(admin, true).await.unwrap();
        }
        self.auth
            .create_invitation(created_by, InvitationRequest::default())
            .await
            .unwrap()
    }

    /// A new person's id.
    async fn person(&self) -> Uuid {
        entra_user(&self.auth, Uuid::now_v7()).await.user_id
    }

    /// The stored row as JSON, every column included.
    pub(super) async fn stored(&self, invitation_id: Uuid) -> Value {
        sqlx::query_scalar(
            "SELECT to_jsonb(invitation) FROM auth.invitation WHERE invitation_id = $1",
        )
        .bind(invitation_id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn invitations(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM auth.invitation")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// Makes an invitation one that ran out an hour ago.
    pub(super) async fn expire(&self, invitation_id: Uuid) {
        sqlx::query(
            "UPDATE auth.invitation SET created_at = now() - interval '2 hours', \
             expires_at = now() - interval '1 hour' WHERE invitation_id = $1",
        )
        .bind(invitation_id)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    pub(super) async fn claim(&self, code: &str, user_id: Uuid) -> Result<Uuid, AuthError> {
        claim(&self.pool, code, user_id).await
    }

    /// The state the list gives an invitation.
    pub(super) async fn state(&self, invitation_id: Uuid) -> InvitationState {
        let listed = self.auth.list_invitations().await.unwrap();
        listed
            .iter()
            .find(|record| record.invitation_id == invitation_id)
            .expect("the invitation is listed")
            .state
    }
}

/// Claims `code` for `user_id` in a transaction of its own; a refusal as the error.
async fn claim(pool: &PgPool, code: &str, user_id: Uuid) -> Result<Uuid, AuthError> {
    let mut transaction = pool.begin().await.unwrap();
    let claimed = claim_invitation(&mut transaction, code, user_id).await?;
    transaction.commit().await.unwrap();
    Ok(claimed.invitation_id)
}

/// The field of an `Invalid` refusal.
fn refused_field<T>(result: Result<T, AuthError>) -> &'static str {
    match result.err() {
        Some(AuthError::Invalid(invalid)) => invalid.field,
        other => panic!("expected an invalid field, got {other:?}"),
    }
}

#[tokio::test]
async fn create_stores_only_the_hash() {
    capture_logs();
    let world = world(Offer::Entra).await;
    let created = world.invitation().await;
    assert_eq!(created.code.len(), 43);
    let (hash, created_at, expires_at): (Vec<u8>, DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
        "SELECT code_hash, created_at, expires_at FROM auth.invitation WHERE invitation_id = $1",
    )
    .bind(created.invitation_id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(hash, refresh_hash(&created.code));
    assert_eq!(expires_at, created.expires_at);
    let off_by = (expires_at - created_at - chrono::Duration::hours(168)).abs();
    assert!(off_by < chrono::Duration::seconds(1), "off by {off_by}");
    let row = world.stored(created.invitation_id).await.to_string();
    assert!(!row.contains(&created.code), "a column holds the code");

    world
        .claim(&created.code, world.person().await)
        .await
        .unwrap();
    world
        .claim(&created.code, world.person().await)
        .await
        .unwrap_err();
    assert!(
        !captured_logs().contains(&created.code),
        "a log line holds the code"
    );
}

#[tokio::test]
async fn create_refuses_bad_lifetimes_and_notes() {
    let world = world(Offer::Entra).await;
    let create = |note: Option<&str>, lifetime_hours: Option<u32>| {
        let request = InvitationRequest {
            note: note.map(str::to_owned),
            lifetime_hours,
        };
        world.auth.create_invitation(None, request)
    };
    for hours in [0, 721] {
        let refused = create(None, Some(hours)).await;
        assert_eq!(refused_field(refused), "lifetime_hours", "{hours}");
        assert_eq!(world.invitations().await, 0, "{hours}");
    }
    for note in ["   ", "a\tb", &"a".repeat(81)] {
        let refused = create(Some(note), None).await;
        assert_eq!(refused_field(refused), "note", "{note:?}");
        assert_eq!(world.invitations().await, 0, "{note:?}");
    }
    let emoji = "🎈".repeat(80);
    for (note, hours) in [(emoji.as_str(), 1), ("  Ana's laptop ", 720)] {
        let created = create(Some(note), Some(hours)).await.unwrap();
        let row = world.stored(created.invitation_id).await;
        assert_eq!(row["note"], note.trim());
    }
}

#[tokio::test]
async fn create_needs_an_enabled_admin() {
    let world = world(Offer::Entra).await;
    let person = world.person().await;
    let create = || {
        world
            .auth
            .create_invitation(Some(person), InvitationRequest::default())
    };
    assert_eq!(create().await.err(), Some(AuthError::NotFound), "no admin");
    world.auth.set_admin_flag(person, true).await.unwrap();
    create().await.unwrap();
    world.disable_by_sql(person).await;
    assert_eq!(create().await.err(), Some(AuthError::NotFound), "disabled");
    assert_eq!(world.invitations().await, 1);
}

#[test]
fn read_invitation_request_refuses_other_shapes() {
    for hours in [json!(0), json!(721), json!(1.5), json!("24"), json!(-1)] {
        let refused = read_invitation_request(&json!({"lifetime_hours": hours}));
        assert_eq!(refused_field(refused), "lifetime_hours", "{hours}");
    }
    let too_big = json!({"lifetime_hours": u64::from(u32::MAX) + 25});
    assert_eq!(
        refused_field(read_invitation_request(&too_big)),
        "lifetime_hours",
        "never cut down to 32 bits"
    );
    let refused = read_invitation_request(&json!({"note": 7}));
    assert_eq!(refused_field(refused), "note");
    for body in [
        json!({"code": "mine"}),
        json!([]),
        json!("note"),
        json!(null),
    ] {
        assert_eq!(
            refused_field(read_invitation_request(&body)),
            "body",
            "{body}"
        );
    }
}

#[tokio::test]
async fn list_is_newest_first_capped_at_200_with_profiles() {
    let world = world(Offer::Entra).await;
    let oldest = world.invitation().await;
    for _ in 1..MAX_LISTED {
        world.invitation().await;
    }
    let admin = world.person().await;
    let newest = world.invitation_by(Some(admin)).await;
    assert_eq!(world.invitations().await, 201);
    let guest = world.person().await;
    world.claim(&newest.code, guest).await.unwrap();

    let listed = world.auth.list_invitations().await.unwrap();
    assert_eq!(listed.len(), 200);
    assert_eq!(listed[0].invitation_id, newest.invitation_id);
    assert!(
        listed
            .windows(2)
            .all(|pair| pair[0].created_at >= pair[1].created_at)
    );
    assert!(
        listed
            .iter()
            .all(|record| record.invitation_id != oldest.invitation_id)
    );
    assert!(listed[1].created_by.is_none(), "made by the operator");
    let first = listed[0].to_json();
    for (field, user_id) in [("created_by", admin), ("used_by", guest)] {
        let handle: String =
            sqlx::query_scalar("SELECT handle::text FROM auth.user_account WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&world.pool)
                .await
                .unwrap();
        assert_eq!(
            first[field],
            json!({"user_id": user_id, "handle": handle, "display_name": "Erin"}),
            "{field}"
        );
    }
    assert_eq!(first["state"], "used");
}

#[tokio::test]
async fn revoke_is_idempotent_and_keeps_used_and_expired_rows() {
    let world = world(Offer::Entra).await;
    let waiting = world.invitation().await;
    let revoked = world
        .auth
        .revoke_invitation(waiting.invitation_id)
        .await
        .unwrap();
    assert_eq!(revoked.state, InvitationState::Revoked);
    assert!(revoked.revoked_at.is_some());
    let row = world.stored(waiting.invitation_id).await;
    assert_eq!(row["code_hash"], Value::Null);
    let again = world
        .auth
        .revoke_invitation(waiting.invitation_id)
        .await
        .unwrap();
    assert_eq!(again.to_json(), revoked.to_json());
    assert_eq!(world.stored(waiting.invitation_id).await, row);

    let used = world.invitation().await;
    world.claim(&used.code, world.person().await).await.unwrap();
    let expired = world.invitation().await;
    world.expire(expired.invitation_id).await;
    for (id, state) in [
        (used.invitation_id, InvitationState::Used),
        (expired.invitation_id, InvitationState::Expired),
    ] {
        let before = world.stored(id).await;
        let record = world.auth.revoke_invitation(id).await.unwrap();
        assert_eq!(record.state, state);
        assert_eq!(world.stored(id).await, before, "{state:?}");
    }
    let unknown = world.auth.revoke_invitation(Uuid::now_v7()).await;
    assert_eq!(unknown.err(), Some(AuthError::NotFound));
}

#[tokio::test]
async fn a_claim_uses_the_code_up_and_names_who_joined() {
    let world = world(Offer::Entra).await;
    let admin = world.person().await;
    let created = world.invitation_by(Some(admin)).await;
    let guest = world.person().await;
    let mut transaction = world.pool.begin().await.unwrap();
    let claimed = claim_invitation(&mut transaction, &created.code, guest)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert_eq!(claimed.invitation_id, created.invitation_id);
    assert_eq!(claimed.created_by, Some(admin));
    let row = world.stored(created.invitation_id).await;
    assert_eq!(row["used_by"], json!(guest));
    assert_eq!(row["code_hash"], Value::Null);
    assert_eq!(
        world.state(created.invitation_id).await,
        InvitationState::Used
    );
}

/// An unknown, used, expired, revoked or overlong code: the caller cannot tell which.
#[tokio::test]
async fn every_refused_code_looks_the_same_and_changes_nothing() {
    let world = world(Offer::Entra).await;
    let guest = world.person().await;
    let used = world.invitation().await;
    world.claim(&used.code, guest).await.unwrap();
    let revoked = world.invitation().await;
    world
        .auth
        .revoke_invitation(revoked.invitation_id)
        .await
        .unwrap();
    let expired = world.invitation().await;
    world.expire(expired.invitation_id).await;
    let waiting = world.invitation().await;
    // Its hash is stored, so only the length check can refuse this one.
    let overlong = "a".repeat(MAX_CODE_CHARS + 1);
    let holder = world.invitation().await;
    store_code(&world, holder.invitation_id, &overlong).await;
    let hash_hex: String = refresh_hash(&waiting.code)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let before = world.table().await;
    for (code, why) in [
        ("never-made", "unknown"),
        ("", "empty"),
        (used.code.as_str(), "used"),
        (revoked.code.as_str(), "revoked"),
        (expired.code.as_str(), "expired"),
        (overlong.as_str(), "overlong"),
        (hash_hex.as_str(), "the stored hash"),
    ] {
        let error = world.claim(code, guest).await.unwrap_err();
        assert_eq!(error, AuthError::InvitationInvalid, "{why}");
        assert_eq!(error.status(), 403, "{why}");
        assert_eq!(error.to_string(), "this invitation cannot be used", "{why}");
    }
    assert_eq!(world.table().await, before);

    // The longest code allowed is looked up.
    let longest = "b".repeat(MAX_CODE_CHARS);
    store_code(&world, holder.invitation_id, &longest).await;
    assert_eq!(world.claim(&longest, guest).await, Ok(holder.invitation_id));
}

/// Makes `code` the code of a waiting invitation.
async fn store_code(world: &World, invitation_id: Uuid, code: &str) {
    sqlx::query("UPDATE auth.invitation SET code_hash = $2 WHERE invitation_id = $1")
        .bind(invitation_id)
        .bind(refresh_hash(code).as_slice())
        .execute(&world.pool)
        .await
        .unwrap();
}

impl World {
    /// Every invitation row, as JSON.
    async fn table(&self) -> Value {
        sqlx::query_scalar(
            "SELECT jsonb_agg(to_jsonb(invitation) ORDER BY invitation_id) FROM auth.invitation",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Runs `first` in a transaction, starts `second` beside it, checks that `second`
    /// waits, then ends the first transaction: what `second` answered.
    async fn race(
        &self,
        code: &str,
        guests: [Uuid; 2],
        first_commits: bool,
    ) -> Result<Uuid, AuthError> {
        let mut first = self.pool.begin().await.unwrap();
        claim_invitation(&mut first, code, guests[0]).await.unwrap();
        let second = self.claim(code, guests[1]);
        tokio::pin!(second);
        assert!(
            tokio::time::timeout(WATCHED, &mut second).await.is_err(),
            "the second claim waits for the first"
        );
        if first_commits {
            first.commit().await.unwrap();
        } else {
            first.rollback().await.unwrap();
        }
        second.await
    }
}

#[tokio::test]
async fn two_claims_of_one_code_let_one_person_in() {
    let world = world(Offer::Entra).await;
    let guests = [world.person().await, world.person().await];
    let created = world.invitation().await;
    let second = world.race(&created.code, guests, true).await;
    assert_eq!(second, Err(AuthError::InvitationInvalid));
    let row = world.stored(created.invitation_id).await;
    assert_eq!(row["used_by"], json!(guests[0]));

    // A sign-in that fails after its claim gives the code back.
    let created = world.invitation().await;
    let second = world.race(&created.code, guests, false).await;
    assert_eq!(second, Ok(created.invitation_id));
    let row = world.stored(created.invitation_id).await;
    assert_eq!(row["used_by"], json!(guests[1]));
}

#[tokio::test]
async fn many_claims_at_once_let_one_person_in() {
    let world = world(Offer::Entra).await;
    let guest = world.person().await;
    for _ in 0..10 {
        let created = world.invitation().await;
        let mut claims = JoinSet::new();
        for _ in 0..8 {
            let (pool, code) = (world.pool.clone(), created.code.clone());
            claims.spawn(async move { claim(&pool, &code, guest).await });
        }
        let answers = claims.join_all().await;
        let admitted = answers.iter().filter(|answer| answer.is_ok()).count();
        assert_eq!(admitted, 1, "{answers:?}");
        assert!(
            answers
                .iter()
                .all(|answer| matches!(answer, Ok(_) | Err(AuthError::InvitationInvalid))),
            "{answers:?}"
        );
    }
}

#[tokio::test]
async fn a_revoke_that_waits_for_a_claim_finds_it_used() {
    let world = world(Offer::Entra).await;
    let guest = world.person().await;
    let created = world.invitation().await;
    let mut transaction = world.pool.begin().await.unwrap();
    claim_invitation(&mut transaction, &created.code, guest)
        .await
        .unwrap();
    let revoke = world.auth.revoke_invitation(created.invitation_id);
    tokio::pin!(revoke);
    assert!(
        tokio::time::timeout(WATCHED, &mut revoke).await.is_err(),
        "the revoke waits for the claim"
    );
    transaction.commit().await.unwrap();
    let record = revoke.await.unwrap();
    assert_eq!(record.state, InvitationState::Used);
    assert!(record.revoked_at.is_none());
}

#[tokio::test]
async fn revoke_waiting_by_takes_only_one_admins_waiting_invitations() {
    let world = world(Offer::Entra).await;
    let (admin, other) = (world.person().await, world.person().await);
    let waiting = [
        world.invitation_by(Some(admin)).await,
        world.invitation_by(Some(admin)).await,
    ];
    let used = world.invitation_by(Some(admin)).await;
    world.claim(&used.code, other).await.unwrap();
    let expired = world.invitation_by(Some(admin)).await;
    world.expire(expired.invitation_id).await;
    let kept = [
        world.invitation_by(Some(other)).await,
        world.invitation().await,
    ];

    let mut connection = world.pool.acquire().await.unwrap();
    assert_eq!(revoke_waiting_by(&mut connection, admin).await, Ok(2));
    assert_eq!(revoke_waiting_by(&mut connection, admin).await, Ok(0));
    drop(connection);
    for invitation in &waiting {
        assert_eq!(
            world.claim(&invitation.code, other).await,
            Err(AuthError::InvitationInvalid)
        );
        assert_eq!(
            world.state(invitation.invitation_id).await,
            InvitationState::Revoked
        );
    }
    for invitation in &kept {
        assert_eq!(
            world.state(invitation.invitation_id).await,
            InvitationState::Waiting
        );
    }
    assert_eq!(world.state(used.invitation_id).await, InvitationState::Used);
    assert_eq!(
        world.state(expired.invitation_id).await,
        InvitationState::Expired
    );
}
