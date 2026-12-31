//! An agent code opens nothing once the device that made it is no longer signed in.

use uuid::Uuid;

use super::agents::{caller, principal, setup, wait_for_account_waiters};
use super::{World, password_user, reset_password};
use crate::{Auth, AuthError, Tokens};

/// An owner with two devices and a code that the first one made.
async fn reserved() -> (World, Auth, Tokens, Tokens, String) {
    let (world, auth, _, _) = setup().await;
    let mut devices = password_user(&auth, &world.pool, "consenting", 2).await;
    let second = devices.remove(1);
    let first = devices.remove(0);
    let code = auth
        .reserve_agent(caller(&first), "consented_agent", "Agent")
        .await
        .unwrap()
        .enrollment_code;
    (world, auth, first, second, code)
}

/// The code answers as a used or expired one does, and nothing of it is spent.
async fn assert_refused(world: &World, auth: &Auth, code: &str) {
    let refused = auth.enroll_agent(&principal(Uuid::new_v4()), code).await;
    assert_eq!(refused.err(), Some(AuthError::EnrollmentInvalid));
    let untouched: (bool, bool, i64) = sqlx::query_as(
        "SELECT a.email_verified_at IS NULL, e.code_hash IS NOT NULL, \
         (SELECT count(*) FROM auth.external_identity x WHERE x.user_id = a.user_id) \
         FROM auth.user_account a JOIN auth.agent_enrollment e USING (user_id)",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(untouched, (true, true, 0));
}

#[tokio::test]
async fn a_code_of_a_removed_device_is_invalid() {
    let (world, auth, first, second, code) = reserved().await;
    auth.revoke_device(caller(&second), first.device_id)
        .await
        .unwrap();
    assert_refused(&world, &auth, &code).await;
}

#[tokio::test]
async fn a_code_is_invalid_after_the_owner_signed_out_everywhere() {
    let (world, auth, first, _, code) = reserved().await;
    auth.revoke_user_sessions(first.user_id).await.unwrap();
    assert_refused(&world, &auth, &code).await;
}

#[tokio::test]
async fn a_password_reset_ends_the_codes_of_the_person_and_of_nobody_else() {
    let (world, auth, first, _, code) = reserved().await;
    reset_password(&auth, &world.pool, "consenting").await;
    assert_refused(&world, &auth, &code).await;

    let other = password_user(&auth, &world.pool, "other", 1)
        .await
        .remove(0);
    let theirs = auth
        .reserve_agent(caller(&other), "their_agent", "Agent")
        .await
        .unwrap();
    // Signed in again, the person takes the same handle and gets a code that works.
    let login = auth
        .login_device("consenting@example.com", "battery staple", first.device_id)
        .await
        .unwrap();
    let again = auth
        .reserve_agent(caller(&login), "consented_agent", "Agent")
        .await
        .unwrap();
    let agent = principal(Uuid::new_v4());
    auth.enroll_agent(&agent, &again.enrollment_code)
        .await
        .unwrap();
    sqlx::query("DELETE FROM auth.outbox")
        .execute(&world.pool)
        .await
        .unwrap();
    reset_password(&auth, &world.pool, "consenting").await;
    auth.sign_in_external(&agent, None).await.unwrap();
    auth.enroll_agent(&principal(Uuid::new_v4()), &theirs.enrollment_code)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_request_from_before_a_password_reset_gets_no_code_after_it() {
    let (world, auth, first, _, _) = reserved().await;
    reset_password(&auth, &world.pool, "consenting").await;
    // The access token of this caller was checked before the reset.
    let late = auth
        .reserve_agent(caller(&first), "late_agent", "Agent")
        .await;
    assert_eq!(late.err(), Some(AuthError::Unauthorized));
}

#[tokio::test]
async fn a_code_is_redeemed_before_a_password_reset_or_not_at_all() {
    for redeems_first in [true, false] {
        let (world, auth, first, _, code) = reserved().await;
        let mut lock = world.pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
            .bind(first.user_id)
            .execute(&mut *lock)
            .await
            .unwrap();
        let agent = principal(Uuid::new_v4());
        // PostgreSQL gives the lock to those who wait in the order in which they came.
        let redeeming = async {
            wait_for_account_waiters(&world.pool, i64::from(!redeems_first)).await;
            auth.enroll_agent(&agent, &code).await.err()
        };
        let resetting = async {
            wait_for_account_waiters(&world.pool, i64::from(redeems_first)).await;
            reset_password(&auth, &world.pool, "consenting").await;
        };
        let releasing = async {
            wait_for_account_waiters(&world.pool, 2).await;
            lock.commit().await.unwrap();
        };
        let (refused, (), ()) = tokio::join!(redeeming, resetting, releasing);
        let expected = (!redeems_first).then_some(AuthError::EnrollmentInvalid);
        assert_eq!(refused, expected, "redeems first: {redeems_first}");
    }
}

#[tokio::test]
async fn a_code_of_a_device_that_is_still_there_works() {
    let (_world, auth, first, second, code) = reserved().await;
    auth.revoke_device(caller(&first), second.device_id)
        .await
        .unwrap();
    auth.enroll_agent(&principal(Uuid::new_v4()), &code)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_redemption_waits_for_a_removal_that_is_not_committed_yet() {
    let (world, auth, first, _, code) = reserved().await;
    let mut removal = world.pool.begin().await.unwrap();
    sqlx::query("UPDATE auth.device SET revoked_at = now() WHERE device_id = $1")
        .bind(first.device_id)
        .execute(&mut *removal)
        .await
        .unwrap();
    let redeeming = auth.clone();
    let redemption = tokio::spawn(async move {
        redeeming
            .enroll_agent(&principal(Uuid::new_v4()), &code)
            .await
    });
    wait_for_device_waiter(&world.pool).await;
    removal.commit().await.unwrap();
    let refused = redemption.await.unwrap();
    assert_eq!(refused.err(), Some(AuthError::EnrollmentInvalid));
}

async fn wait_for_device_waiter(pool: &sqlx::PgPool) {
    use std::time::Duration;

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND query LIKE '%FROM auth.device d %'",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the redemption reaches the device's lock");
}
