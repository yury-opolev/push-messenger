//! A pass over an archive with legal holds: of push-audit, refused, and set by a person. Everything
//! else in the pass still runs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use push_audit::AuditConfig;
use push_audit::record::Timestamp;
use push_audit::retention::Policy;
use push_audit_svc::Trail;
use push_audit_svc::erasure::pg::PgDataKeys;
use push_audit_svc::erasure::request::Eraser;
use push_audit_svc::erasure::{DataKeys, Month};
use push_audit_svc::retention::holds::{HoldBook, PgHoldLog};
use push_audit_svc::retention::passes::{self, PassState};
use push_audit_svc::retention::{PASS_LOCK, RetentionLoop};
use push_audit_svc::sink::bucket::{
    Change, Extension, LockSettings, ObjectVersion, Provider, Retention, VersionDelete,
};
use push_audit_svc::sink::{HoldLog, LegalHold, SinkError, TrailStore, VersionedBucket};
use push_blob::keys::LocalKeyWrapper;
use push_store::Connector;
use sqlx::{Connection, PgConnection};
use tokio_util::sync::CancellationToken;

use crate::admin_pg::finalized_days;
use crate::common::memory;
use crate::hot_world::HotWorld;
use crate::retention::{old_hot_row, retention, tombstone};
use crate::world::World;

/// The archive refuses to clear this hold of push-audit.
const REFUSED: &str = "days/0/2026-07-20/part-0";
/// A person holds this one.
const BY_HAND: &str = "days/0/2026-10-20/part-0";
/// push-audit held this one and may clear it.
const OWN: &str = "days/0/2026-11-20/part-0";

/// An Azure container with three held objects.
#[derive(Debug, Default)]
struct Refusing {
    /// The names whose hold was cleared.
    cleared: Mutex<Vec<String>>,
    /// The archive does not list its holds.
    is_unlisted: AtomicBool,
    /// The archive has no time to clear a hold.
    is_busy: AtomicBool,
}

fn unasked<T>() -> Result<T, SinkError> {
    Err(SinkError::Request("the pass does not ask for this".into()))
}

#[async_trait::async_trait]
impl VersionedBucket for Refusing {
    fn provider(&self) -> Provider {
        Provider::Azure
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        let names = [REFUSED, BY_HAND, OWN].into_iter();
        let held = names.filter(|name| name.starts_with(prefix));
        Ok(held
            .map(|name| ObjectVersion {
                name: name.into(),
                version: "1".into(),
                delete_marker: false,
                written: None,
                tier: None,
                size: None,
            })
            .collect())
    }

    async fn lock_settings(&self) -> Result<LockSettings, SinkError> {
        unasked()
    }

    async fn retention(&self, _: &str, _: &str) -> Result<Option<Retention>, SinkError> {
        unasked()
    }

    async fn delete_current(&self, _: &str) -> Result<Change, SinkError> {
        unasked()
    }

    async fn replace(&self, _: &str, _: Vec<u8>) -> Result<Change, SinkError> {
        unasked()
    }

    async fn extend_retention(
        &self,
        _: &str,
        _: &str,
        _: DateTime<Utc>,
    ) -> Result<Extension, SinkError> {
        unasked()
    }

    async fn delete_version(&self, _: &str, _: &str) -> Result<VersionDelete, SinkError> {
        unasked()
    }
}

#[async_trait::async_trait]
impl LegalHold for Refusing {
    async fn set_hold(&self, name: &str, _: &str, held: bool) -> Result<(), SinkError> {
        if self.is_busy.load(Ordering::SeqCst) {
            return Err(SinkError::Request("HTTP 503: ServerBusy".into()));
        }
        if name == OWN && !held {
            self.cleared.lock().unwrap().push(name.into());
            return Ok(());
        }
        Err(SinkError::HoldRefused {
            name: name.into(),
            answer: "HTTP 403: AuthorizationPermissionMismatch".into(),
            right: Provider::Azure.hold_right(),
        })
    }

    async fn list(&self, prefix: &str) -> Result<Vec<(ObjectVersion, bool)>, SinkError> {
        if self.is_unlisted.load(Ordering::SeqCst) {
            return Err(SinkError::Request("HTTP 403: no right to list".into()));
        }
        let mut listed = Vec::new();
        for version in self.versions(prefix).await? {
            let held = self.held(&version.name, "1").await?;
            listed.push((version, held));
        }
        Ok(listed)
    }

    async fn held(&self, name: &str, _: &str) -> Result<bool, SinkError> {
        let is_on = !self
            .cleared
            .lock()
            .unwrap()
            .iter()
            .any(|cleared| cleared == name);
        Ok(is_on)
    }
}

fn refusing_archive() -> (TrailStore, Arc<Refusing>) {
    let objects = Arc::new(object_store::memory::InMemory::new());
    let refusing = Arc::new(Refusing::default());
    let store = TrailStore::versioned(objects, refusing.clone());
    (store.with_holder(refusing.clone()), refusing)
}

async fn connection(world: &World) -> PgConnection {
    PgConnection::connect_with(&world.drain_options())
        .await
        .unwrap()
}

/// The hold was just turned off, and push-audit wrote down two of the three holds.
async fn turned_off(world: &World) {
    let mut book = connection(world).await;
    for (name, day) in [(REFUSED, "2026-07-20"), (OWN, "2026-11-20")] {
        let key = (name.to_string(), "1".to_string());
        let day = day.parse().unwrap();
        book.note_own(&key, day).await.unwrap();
    }
}

fn now() -> Timestamp {
    Timestamp("2026-12-30T00:00:00Z".parse().unwrap())
}

#[tokio::test]
async fn expiry_and_the_marks_go_on_when_a_hold_cannot_be_cleared() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let gone = uuid::Uuid::from_u128(1);
    tombstone(&world, gone, Duration::days(40)).await;
    let maintenance = old_hot_row(&hot, gone).await;
    let (mut drain, _archive) = finalized_days(&world, &memory()).await;
    turned_off(&world).await;
    let (archive, refusing) = refusing_archive();
    let pass = RetentionLoop {
        policy: Policy::new(&retention(3, 3)),
        shard: 0,
        archive,
        eraser: None,
        hot: Some(maintenance),
    };

    let done = pass.tick(&mut drain, now()).await.unwrap();

    assert_eq!((done.expired.hot_rows, done.days_marked), (1, 7));
    assert_eq!(*refusing.cleared.lock().unwrap(), [OWN]);
    let holds = done.holds;
    assert_eq!((holds.own, holds.refused, holds.not_own), (1, 1, 1));
    let refused = done.hold_refused.expect("the refusal is reported");
    for part in [
        REFUSED,
        "HTTP 403",
        "immutableStorage/runAsSuperUser/action",
    ] {
        assert!(refused.contains(part), "{refused}");
    }

    let again = pass.tick(&mut drain, now()).await.unwrap();
    assert!(again.hold_refused.is_some(), "the next pass tries again");
    assert_eq!(again.holds, holds);
}

#[tokio::test]
async fn the_keys_of_a_held_day_stay_and_the_other_months_expire() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let wrapper = Arc::new(LocalKeyWrapper::from_keys([2; 32], None));
    let keys = Arc::new(PgDataKeys::new(&hot.connector(), &hot.roles, wrapper));
    let subject = uuid::Uuid::from_u128(1);
    let months: Vec<Month> = ["2026-05", "2026-07", "2026-10", "2026-11"]
        .map(|month| month.parse().unwrap())
        .into();
    for month in &months {
        keys.current(subject, *month).await.unwrap();
    }
    turned_off(&world).await;
    let pass = RetentionLoop {
        policy: Policy::new(&retention(3, 3)),
        shard: 0,
        archive: refusing_archive().0,
        eraser: Some(Eraser::new(
            keys.clone(),
            Trail::of(&AuditConfig::default()),
        )),
        hot: None,
    };

    let done = pass.tick(&mut world.drain().await, now()).await.unwrap();

    assert_eq!(done.expired.key_months, 2);
    let left = keys.months(subject, months[3]).await.unwrap();
    assert_eq!(
        left,
        months[1..3],
        "one was refused, a person holds the other"
    );

    let eraser = Eraser::new(keys.clone(), Trail::of(&AuditConfig::default()));
    let reason = "erasure_request".parse().unwrap();
    let mut drain = connection(&world).await;
    let erased = eraser
        .erase(&mut drain, &pass.archive, (subject, months[3]), &reason)
        .await
        .unwrap();
    assert!(erased.months.is_empty());
    assert_eq!(erased.held_months, ["2026-07", "2026-10"]);
}

#[tokio::test]
async fn expiry_and_the_marks_go_on_when_the_holds_cannot_be_listed() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let gone = uuid::Uuid::from_u128(1);
    tombstone(&world, gone, Duration::days(40)).await;
    let maintenance = old_hot_row(&hot, gone).await;
    let (mut drain, _archive) = finalized_days(&world, &memory()).await;
    let (archive, refusing) = refusing_archive();
    refusing.is_unlisted.store(true, Ordering::SeqCst);
    let mut pass = holds_only(archive);
    pass.hot = Some(maintenance);
    let mut state = connection(&world).await;
    assert_eq!(
        passes::last(&mut state).await.unwrap(),
        PassState::default()
    );

    let done = pass.tick(&mut drain, now()).await.unwrap();

    assert_eq!((done.expired.hot_rows, done.days_marked), (1, 7));
    let failed = done
        .hold_failed
        .as_deref()
        .expect("the failure is reported");
    assert!(failed.contains("no right to list"), "{failed}");
    assert!(!done.is_complete());
    let failed = PassState {
        last_complete_at: None,
        last_failed: true,
    };
    assert_eq!(passes::last(&mut state).await.unwrap(), failed);

    refusing.is_unlisted.store(false, Ordering::SeqCst);
    assert!(pass.tick(&mut drain, now()).await.unwrap().is_complete());
    let complete = PassState {
        last_complete_at: Some(now().0),
        last_failed: false,
    };
    assert_eq!(passes::last(&mut state).await.unwrap(), complete);

    refusing.is_unlisted.store(true, Ordering::SeqCst);
    let later = Timestamp(now().0 + Duration::hours(1));
    pass.tick(&mut drain, later).await.unwrap();
    let state = passes::last(&mut state).await.unwrap();
    assert_eq!(
        state.last_complete_at,
        Some(now().0),
        "the older time stays"
    );
    assert!(state.last_failed);
}

#[tokio::test]
async fn a_pass_that_left_something_undone_is_not_complete() {
    let world = World::new().await;
    turned_off(&world).await;
    let (archive, refusing) = refusing_archive();
    let mut pass = holds_only(archive);
    let mut drain = world.drain().await;
    refusing.is_busy.store(true, Ordering::SeqCst);
    let busy = pass.tick(&mut drain, now()).await.unwrap();
    assert_eq!((busy.holds_unclear, busy.is_complete()), (2, false));
    refusing.is_busy.store(false, Ordering::SeqCst);
    let refused = pass.tick(&mut drain, now()).await.unwrap();
    assert!(refused.hold_refused.is_some() && refused.is_complete());

    let hot = HotWorld::new().await;
    let gone = uuid::Uuid::from_u128(1);
    tombstone(&world, gone, Duration::days(40)).await;
    pass.hot = Some(old_hot_row(&hot, gone).await);
    sqlx::query("DROP FUNCTION audit.expire_subject")
        .execute(&hot.owner)
        .await
        .unwrap();
    let left = pass.tick(&mut drain, now()).await.unwrap();
    assert!(left.expired.hot_failed && !left.is_complete());
    let state = passes::last(&mut connection(&world).await).await.unwrap();
    assert!(state.last_failed);
}

#[tokio::test]
async fn no_key_is_destroyed_while_the_holds_are_unknown() {
    let world = World::new().await;
    let hot = HotWorld::new().await;
    let wrapper = Arc::new(LocalKeyWrapper::from_keys([2; 32], None));
    let keys = Arc::new(PgDataKeys::new(&hot.connector(), &hot.roles, wrapper));
    let month: Month = "2026-05".parse().unwrap();
    let (live, deleted) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
    tombstone(&world, deleted, Duration::days(40)).await;
    for subject in [live, deleted] {
        keys.current(subject, month).await.unwrap();
    }
    let (mut drain, _archive) = finalized_days(&world, &memory()).await;
    let (archive, refusing) = refusing_archive();
    refusing.is_unlisted.store(true, Ordering::SeqCst);
    let mut pass = holds_only(archive);
    pass.eraser = Some(Eraser::new(
        keys.clone(),
        Trail::of(&AuditConfig::default()),
    ));

    let done = pass.tick(&mut drain, now()).await.unwrap();

    assert_eq!((done.expired.key_months, done.days_marked), (0, 7));
    assert!(done.keys_waiting.is_some());
    assert!(!done.is_complete());
    for subject in [live, deleted] {
        assert_eq!(keys.months(subject, month).await.unwrap(), [month]);
    }

    refusing.is_unlisted.store(false, Ordering::SeqCst);
    let done = pass.tick(&mut drain, now()).await.unwrap();
    assert_eq!(done.expired.key_months, 2);
    assert!(done.is_complete());
}

/// The archive refuses to hold a version that nobody holds.
fn free_archive() -> TrailStore {
    let (store, refusing) = refusing_archive();
    refusing.cleared.lock().unwrap().push(REFUSED.into());
    store
}

#[tokio::test]
async fn a_hold_that_cannot_be_set_still_stops_the_pass() {
    let world = World::new().await;
    let mut held = retention(3, 3);
    held.legal_hold = true;
    let pass = RetentionLoop {
        policy: Policy::new(&held),
        shard: 0,
        archive: free_archive(),
        eraser: None,
        hot: None,
    };

    let refused = pass
        .tick(&mut world.drain().await, Timestamp(Utc::now()))
        .await
        .unwrap_err();

    assert!(refused.to_string().contains("runAsSuperUser"), "{refused}");
    let state = passes::last(&mut connection(&world).await).await.unwrap();
    assert!(state.last_failed);
}

#[tokio::test]
async fn only_one_process_runs_a_pass_at_a_time() {
    let world = World::new().await;
    turned_off(&world).await;
    let (archive, refusing) = refusing_archive();
    let pass = holds_only(archive);
    let mut other = connection(&world).await;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(PASS_LOCK)
        .execute(&mut other)
        .await
        .unwrap();

    let skipped = pass.tick(&mut world.drain().await, now()).await.unwrap();
    assert!(skipped.skipped);
    assert_eq!(skipped.swept, 0);
    assert!(refusing.cleared.lock().unwrap().is_empty());

    other.close().await.unwrap();
    pass.tick(&mut world.drain().await, now()).await.unwrap();
    assert_eq!(*refusing.cleared.lock().unwrap(), [OWN]);
}

#[tokio::test]
async fn the_book_in_postgres_keeps_who_set_a_hold() {
    let world = World::new().await;
    let mut book = connection(&world).await;
    let key = |name: &str| (name.to_string(), "1".to_string());
    let day = "2026-12-20".parse().unwrap();
    book.note_own(&key("a"), day).await.unwrap();
    book.note_own(&key("b"), day).await.unwrap();
    book.clearing(&key("b")).await.unwrap();

    // A list that is older than the note of `a` does not take it over.
    let held: Vec<_> = ["a", "b", "c"].map(|name| (key(name), day)).into();
    book.note_others(&held).await.unwrap();
    book.refused(&key("a")).await.unwrap();

    let mut all = book.all().await.unwrap();
    all.sort_by(|one, other| one.key.cmp(&other.key));
    let own: Vec<bool> = all.iter().map(|noted| noted.own).collect();
    assert_eq!(own, [true, false, false]);
    assert!(all.iter().all(|noted| !noted.clearing));
    let counts = book.counts().await.unwrap();
    assert_eq!((counts.own, counts.refused, counts.not_own), (1, 1, 2));
    book.forget_refusals().await.unwrap();
    assert_eq!(book.counts().await.unwrap().refused, 0);
    book.clearing(&key("a")).await.unwrap();
    book.kept(&key("a")).await.unwrap();
    assert!(
        book.all()
            .await
            .unwrap()
            .iter()
            .all(|noted| !noted.clearing)
    );
    book.gone(&[key("a"), key("c")]).await.unwrap();
    assert_eq!(book.all().await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_hold_on_a_new_object_is_written_down_and_a_lost_database_stops_nothing() {
    let world = World::new().await;
    let log = PgHoldLog(Connector::from_options(world.drain_options()));
    assert_eq!(
        format!("{log:?}"),
        "PgHoldLog",
        "no address and no password"
    );

    log.held("days/0/2026-12-20/part-0", "v1").await;
    log.held("lock-probe/probe-1", "v1").await;

    let mut book = connection(&world).await;
    let all = book.all().await.unwrap();
    assert_eq!(all.len(), 1, "the probe has no day");
    assert_eq!(all[0].key.0, "days/0/2026-12-20/part-0");
    assert!(all[0].own);

    let nowhere = "postgres://drain@127.0.0.1:1/none".parse().unwrap();
    let lost = PgHoldLog(Connector::from_options(nowhere));
    lost.held("days/0/2026-12-21/part-0", "v1").await;
    assert_eq!(book.all().await.unwrap().len(), 1);
}

fn holds_only(archive: TrailStore) -> RetentionLoop {
    RetentionLoop {
        policy: Policy::new(&retention(3, 3)),
        shard: 0,
        archive,
        eraser: None,
        hot: None,
    }
}

/// Runs the loop until `is_done` or for at most ten seconds, and then stops it.
async fn run_until(pass: RetentionLoop, connector: Connector, is_done: impl Fn() -> bool) {
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let running = tokio::spawn(async move { pass.run(&connector, &stop).await });
    for _ in 0..200 {
        if is_done() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    shutdown.cancel();
    running.await.unwrap();
}

#[tokio::test]
async fn the_loop_runs_a_pass_at_once_and_stops_with_the_service() {
    let world = World::new().await;
    turned_off(&world).await;
    let (archive, refusing) = refusing_archive();
    let connector = Connector::from_options(world.drain_options());
    let is_cleared = || !refusing.cleared.lock().unwrap().is_empty();

    run_until(holds_only(archive), connector, is_cleared).await;

    assert_eq!(*refusing.cleared.lock().unwrap(), [OWN]);
    let mut book = connection(&world).await;
    let holds = book.counts().await.unwrap();
    assert_eq!((holds.own, holds.refused, holds.not_own), (1, 1, 1));
}

#[tokio::test]
async fn the_loop_waits_for_another_process_and_survives_a_lost_database() {
    let world = World::new().await;
    turned_off(&world).await;
    let mut other = connection(&world).await;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(PASS_LOCK)
        .execute(&mut other)
        .await
        .unwrap();
    let nowhere = "postgres://drain@127.0.0.1:1/none".parse().unwrap();
    for options in [world.drain_options(), nowhere] {
        let (archive, refusing) = refusing_archive();
        let started = std::time::Instant::now();
        let is_done = || started.elapsed() > std::time::Duration::from_secs(1);
        run_until(
            holds_only(archive),
            Connector::from_options(options),
            is_done,
        )
        .await;
        assert!(refusing.cleared.lock().unwrap().is_empty());
    }
}
