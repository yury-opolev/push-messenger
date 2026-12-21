//! The lock probe against a store that refuses changes, and against stores that allow them.

use std::fmt;
use std::sync::Arc;

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};

use super::*;

/// What the fake store does with a change of an existing object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// Refuses it, as a locked object does.
    Refuse,
    Allow,
    /// Fails for another reason, such as the network.
    Fail,
    /// Makes the change but reports a refusal, as a broken store might.
    ChangeAndRefuse,
}

/// An object store in memory that creates objects, and answers overwrites and deletes as its
/// settings say.
#[derive(Debug)]
struct Fake {
    inner: InMemory,
    overwrite: Answer,
    delete: Answer,
}

impl Fake {
    fn store(overwrite: Answer, delete: Answer) -> TrailStore {
        let inner = InMemory::new();
        TrailStore::new(Arc::new(Fake {
            inner,
            overwrite,
            delete,
        }))
    }
}

impl fmt::Display for Fake {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Fake")
    }
}

fn locked(path: &Path) -> object_store::Error {
    object_store::Error::Precondition {
        path: path.to_string(),
        source: "the retention policy refuses the change".into(),
    }
}

fn unreachable_store() -> object_store::Error {
    object_store::Error::Generic {
        store: "Fake",
        source: "connection reset".into(),
    }
}

#[async_trait::async_trait]
impl ObjectStore for Fake {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> Result<PutResult> {
        if matches!(options.mode, PutMode::Create) {
            return self.inner.put_opts(location, payload, options).await;
        }
        match self.overwrite {
            Answer::Refuse => Err(locked(location)),
            Answer::Allow => self.inner.put_opts(location, payload, options).await,
            Answer::Fail => Err(unreachable_store()),
            Answer::ChangeAndRefuse => {
                self.inner.put_opts(location, payload, options).await?;
                Err(locked(location))
            }
        }
    }

    async fn put_multipart_opts(
        &self,
        _: &Path,
        _: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        Err(unreachable_store())
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        match self.delete {
            Answer::Allow => self.inner.delete_stream(locations),
            Answer::Fail => stream::once(async { Err(unreachable_store()) }).boxed(),
            _ => stream::once(async { Err(locked(&Path::from("probe"))) }).boxed(),
        }
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> Result<()> {
        Err(unreachable_store())
    }
}

/// The refusal of the fake backend: a failed precondition.
fn refusal(error: &SinkError) -> bool {
    matches!(
        error,
        SinkError::Store(object_store::Error::Precondition { .. })
    )
}

fn now() -> Timestamp {
    "2026-12-21T05:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn a_store_that_refuses_with_its_own_error_passes_and_keeps_the_probe() {
    let store = Fake::store(Answer::Refuse, Answer::Refuse);

    let name = probe(&store, refusal, now()).await.unwrap();

    assert!(
        name.starts_with("lock-probe/20261221T050000.000000Z-"),
        "{name}"
    );
    let kept = store.read(&name).await.unwrap().unwrap();
    let expected = format!("push-audit lock probe {name}");
    assert_eq!(kept.as_ref(), expected.as_bytes());
    assert_eq!(store.list(PROBE_FOLDER).await.unwrap(), [name]);
}

#[tokio::test]
async fn a_store_that_allows_changes_or_fails_otherwise_proves_nothing() {
    let cases = [
        (Answer::Allow, Answer::Refuse),
        (Answer::Refuse, Answer::Allow),
        (Answer::Fail, Answer::Refuse),
        (Answer::Refuse, Answer::Fail),
        (Answer::ChangeAndRefuse, Answer::Refuse),
    ];
    let mut refused = Vec::new();
    for (overwrite, delete) in cases {
        let store = Fake::store(overwrite, delete);
        refused.push(probe(&store, refusal, now()).await.unwrap_err());
    }

    assert!(matches!(refused[0], LockError::Unlocked("overwritten")));
    assert!(matches!(refused[1], LockError::Unlocked("deleted")));
    assert!(matches!(refused[2], LockError::Inconclusive(_)));
    assert!(matches!(refused[3], LockError::Inconclusive(_)));
    assert!(matches!(refused[4], LockError::Changed));
    assert!(refused[1].to_string().contains("retention policy"));
    let broken = TrailStore::files(Arc::new(InMemory::new()), "gone".into());
    let unwritable = probe(&broken, refusal, now()).await.unwrap_err();
    assert!(matches!(unwritable, LockError::Write(_)));
}

#[test]
fn s3_is_verified_local_files_need_the_override_and_azure_and_gcs_are_refused() {
    assert_eq!(check("s3://bucket/trail", false).unwrap(), Backend::S3);
    assert_eq!(check("file:///trail", true).unwrap(), Backend::Files);
    assert!(matches!(
        check("file:///trail", false),
        Err(LockError::NotLockable)
    ));
    for (url, name) in [
        ("https://account.blob.core.windows.net/trail", "azure"),
        ("gs://bucket/trail", "gcs"),
    ] {
        let refused = check(url, true).unwrap_err();
        assert!(matches!(refused, LockError::Unsupported(backend) if backend == name));
        let message = refused.to_string();
        assert!(
            message.contains(&format!("WORM verification for {name}")),
            "{message}"
        );
        assert!(
            message.contains("S7e") && !message.contains("bucket"),
            "{message}"
        );
    }
    assert!(matches!(
        check("ftp://host/trail", true),
        Err(LockError::Unknown)
    ));
    assert!(matches!(check("not a url", true), Err(LockError::Unknown)));
}

#[tokio::test]
async fn only_an_s3_archive_is_probed() {
    let demand = Demand {
        unlocked_override: true,
        days: 365,
        now: now(),
    };
    let (versioned, _) = crate::sink::fake_bucket::FakeVersionedBucket::store(Default::default());
    let (backend, probe) = verify(&versioned, "s3://bucket/trail", demand)
        .await
        .unwrap();
    assert_eq!(backend, Backend::S3);
    assert!(probe.unwrap().starts_with("lock-probe/"));

    let files = Fake::store(Answer::Allow, Answer::Allow);
    let unverified = verify(&files, "file:///trail", demand).await.unwrap();
    assert_eq!(unverified, (Backend::Files, None));
    let refused = verify(&files, "gs://bucket/trail", demand).await;
    assert!(matches!(refused, Err(LockError::Unsupported("gcs"))));
}

#[test]
fn the_lock_keeps_records_for_the_longer_retention() {
    let retention = |days, deleted_account_days| push_audit::Retention {
        days,
        deleted_account_days,
        legal_hold: false,
    };

    assert_eq!(lock_days(&retention(Some(365), Some(730))), 730);
    assert_eq!(lock_days(&retention(Some(400), Some(30))), 400);
    assert_eq!(lock_days(&retention(None, None)), 0);
}
