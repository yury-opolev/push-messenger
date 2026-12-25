//! A renewal that is sent twice, known by its request id (docs/token-renewal.md).

use std::io;
use std::sync::{Mutex, OnceLock};

use push_auth_core::{REFRESH_REPEAT_WINDOW, Tokens};

use super::*;

/// Alice's phone, signed in.
async fn phone(world: &World) -> Tokens {
    let registration = verified(world, "alice").await;
    let phone = world
        .auth
        .register_device(&registration, Uuid::now_v7(), "Phone", "ios");
    phone.await.unwrap()
}

/// As if `seconds` had passed since every rotation.
async fn later(world: &World, seconds: u64) {
    sqlx::query(
        "UPDATE auth.refresh_token SET rotated_at = rotated_at - make_interval(secs => $1)",
    )
    .bind(seconds as f64)
    .execute(&world.pool)
    .await
    .unwrap();
}

async fn count(world: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM auth.refresh_token")
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

/// Neither `token` nor any other of the device's works any more.
async fn assert_signed_out(world: &World, tokens: &[&Tokens]) {
    for tokens in tokens {
        let renewed = world.auth.refresh(&tokens.refresh_token).await;
        assert_eq!(renewed, Err(AuthError::Unauthorized));
    }
}

#[tokio::test]
async fn the_same_request_gets_the_same_refresh_token_for_a_day() {
    let world = world().await;
    let (first, id) = (phone(&world).await, Some(Uuid::new_v4()));
    let renewed = world.auth.renew(&first.refresh_token, id).await.unwrap();
    assert_ne!(renewed.refresh_token, first.refresh_token);
    let rows = count(&world).await;
    let hour = 60 * 60;
    for seconds in [0, 31, 23 * hour - 31, 0, 0, 0, 0, 0, 0, 0] {
        later(&world, seconds).await;
        let again = world.auth.renew(&first.refresh_token, id).await.unwrap();
        assert_eq!(again.refresh_token, renewed.refresh_token);
        assert_ne!(again.access_token, renewed.access_token);
        let caller = world.auth.authenticate(&again.access_token).await;
        assert_eq!(caller, Ok(super::caller(&first)));
        let left = again.refresh_expires_in_s;
        assert!((30 * 24 * hour as i64 - 60..=30 * 24 * hour as i64).contains(&left));
    }
    assert_eq!(count(&world).await, rows, "a repeat adds no row");

    later(&world, REFRESH_REPEAT_WINDOW.as_secs() - 23 * hour).await;
    let late = world.auth.renew(&first.refresh_token, id).await;
    assert_eq!(late, Err(AuthError::Unauthorized));
    assert_signed_out(&world, &[&renewed]).await;
}

/// The repeat is served first, and the first request arrives late: the token that the app
/// holds goes on working.
#[tokio::test]
async fn a_first_request_that_arrives_late_cuts_nothing_off() {
    let world = world().await;
    let (first, id) = (phone(&world).await, Some(Uuid::new_v4()));
    let held = world.auth.renew(&first.refresh_token, id).await.unwrap();
    world.auth.renew(&first.refresh_token, id).await.unwrap();
    later(&world, 25 * 60).await;
    let next = Some(Uuid::new_v4());
    world.auth.renew(&held.refresh_token, next).await.unwrap();
}

#[tokio::test]
async fn equal_requests_at_the_same_moment_get_one_successor() {
    let world = world().await;
    let (first, id) = (phone(&world).await, Some(Uuid::new_v4()));
    let rows = count(&world).await;
    let renew = || world.auth.renew(&first.refresh_token, id);
    let (one, other) = tokio::join!(renew(), renew());
    assert_eq!(one.unwrap().refresh_token, other.unwrap().refresh_token);
    assert_eq!(count(&world).await, rows + 1);
}

#[tokio::test]
async fn once_the_successor_is_used_a_repeat_is_reuse() {
    let world = world().await;
    let (first, id) = (phone(&world).await, Some(Uuid::new_v4()));
    let second = world.auth.renew(&first.refresh_token, id).await.unwrap();
    let third = world
        .auth
        .renew(&second.refresh_token, Some(Uuid::new_v4()));
    let third = third.await.unwrap();
    let repeat = world.auth.renew(&first.refresh_token, id).await;
    assert_eq!(repeat, Err(AuthError::Unauthorized));
    assert_signed_out(&world, &[&third]).await;
}

#[tokio::test]
async fn using_the_successor_clears_what_the_repeat_needed() {
    let world = world().await;
    let (first, id) = (phone(&world).await, Some(Uuid::new_v4()));
    let second = world.auth.renew(&first.refresh_token, id).await.unwrap();
    let next = Some(Uuid::new_v4());
    world.auth.renew(&second.refresh_token, next).await.unwrap();
    for (tokens, kept) in [(&first, None), (&second, next)] {
        let row: (Option<Uuid>, bool) = sqlx::query_as(
            "SELECT rotation_request_id, rotation_salt IS NOT NULL FROM auth.refresh_token \
             WHERE token_hash = $1",
        )
        .bind(refresh_hash(&tokens.refresh_token).as_slice())
        .fetch_one(&world.pool)
        .await
        .unwrap();
        assert_eq!(row, (kept, kept.is_some()));
    }
}

/// Without the id of the rotation the rule of 30 seconds holds, whichever of the two
/// requests had none.
#[tokio::test]
async fn another_request_has_the_grace_window_only() {
    let some = || Some(Uuid::new_v4());
    for (rotated_by, repeated_by) in [(some(), some()), (some(), None), (None, some())] {
        let world = world().await;
        let first = phone(&world).await;
        let renew = |id| world.auth.renew(&first.refresh_token, id);
        let lost = renew(rotated_by).await.unwrap();
        let retried = renew(repeated_by).await.unwrap();
        assert_ne!(retried.refresh_token, lost.refresh_token);
        // What the first request got is cut off, so it cannot be had again.
        let again = renew(rotated_by).await.unwrap();
        assert_ne!(again.refresh_token, lost.refresh_token);
        assert_ne!(again.refresh_token, retried.refresh_token);

        after_the_grace_window(&world.pool).await;
        assert_eq!(renew(repeated_by).await, Err(AuthError::Unauthorized));
        assert_signed_out(&world, &[&again]).await;
    }
}

#[tokio::test]
async fn a_repeat_passes_the_checks_of_a_renewal() {
    for (end, refused) in [
        (
            "UPDATE auth.device SET revoked_at = now()",
            AuthError::Unauthorized,
        ),
        (
            "UPDATE auth.user_account SET disabled_at = now()",
            AuthError::Unauthorized,
        ),
        (
            "UPDATE auth.device SET session_expires_at = 1",
            AuthError::SessionExpired,
        ),
    ] {
        let world = world().await;
        let (first, id) = (phone(&world).await, Some(Uuid::new_v4()));
        world.auth.renew(&first.refresh_token, id).await.unwrap();
        sqlx::query(end).execute(&world.pool).await.unwrap();
        let repeat = world.auth.renew(&first.refresh_token, id).await;
        assert_eq!(repeat, Err(refused), "{end}");
    }
}

#[tokio::test]
async fn the_table_and_the_log_hold_no_token() {
    let lines = log();
    let world = world().await;
    let (first, id) = (phone(&world).await, Uuid::new_v4());
    let renew = || world.auth.renew(&first.refresh_token, Some(id));
    let renewed = renew().await.unwrap();
    renew().await.unwrap();

    let rows: Vec<String> = sqlx::query_scalar("SELECT t::text FROM auth.refresh_token t")
        .fetch_all(&world.pool)
        .await
        .unwrap();
    let salt: Vec<u8> = sqlx::query_scalar(
        "SELECT rotation_salt FROM auth.refresh_token WHERE rotation_salt IS NOT NULL",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let log = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    let device = first.device_id.to_string();
    let mut lines = log.lines().filter(|line| line.contains(&device));
    assert!(lines.any(|line| line.contains("repeated=true")), "{log}");
    for tokens in [&first, &renewed] {
        let token = &tokens.refresh_token;
        let in_hex = hex(token.as_bytes());
        for row in &rows {
            assert!(!row.contains(token) && !row.contains(&in_hex));
        }
        assert!(!log.contains(token) && !log.contains(&tokens.access_token));
    }
    assert!(!log.contains(&id.to_string()) && !log.contains(&hex(&salt)));
}

/// The log of every test of this program: a log for one thread misses lines while other
/// tests run.
fn log() -> &'static Lines {
    static LOG: OnceLock<Lines> = OnceLock::new();
    LOG.get_or_init(|| {
        let lines = Lines::default();
        let writer = lines.clone();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .init();
        lines
    })
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The table before 0014 with a row in it is migrated, and the statements of the version
/// before still work on it.
#[tokio::test]
async fn an_older_service_works_beside_the_new_table() {
    let world = world().await;
    let first = phone(&world).await;
    for back in [
        "ALTER TABLE auth.refresh_token DROP COLUMN rotation_request_id, \
         DROP COLUMN rotation_salt",
        "DELETE FROM _sqlx_migrations WHERE version = 14",
    ] {
        sqlx::query(back).execute(&world.pool).await.unwrap();
    }
    let port = world._container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    migrate_database(&url).await.unwrap();
    // A connection keeps the statements it prepared for the table as it was.
    let pool = PgPool::connect(&url).await.unwrap();
    let next = [9u8; 32];
    sqlx::query(
        "INSERT INTO auth.refresh_token (token_hash, device_id, expires_at) \
         VALUES ($1, $2, now() + make_interval(secs => 60))",
    )
    .bind(next.as_slice())
    .bind(first.device_id)
    .execute(&pool)
    .await
    .unwrap();
    let rotated = sqlx::query(
        "UPDATE auth.refresh_token SET rotated_to = $2, rotated_at = statement_timestamp() \
         WHERE token_hash = $1",
    )
    .bind(refresh_hash(&first.refresh_token).as_slice())
    .bind(next.as_slice())
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(rotated.rows_affected(), 1);
}
