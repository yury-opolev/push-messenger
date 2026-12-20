use super::super::envelope::{Envelope, Keys, tests::MemoryKeys};
use super::*;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tracing::{Instrument, instrument::WithSubscriber};

mod context;
use context::Context;

struct StorageAdapter<F> {
    factory: F,
}

impl<F> StorageAdapter<F> {
    fn new(factory: F) -> Self {
        Self { factory }
    }
}

impl<F, K> EnvelopeFactory for StorageAdapter<F>
where
    F: Fn() -> Result<Envelope<K>, String> + Clone + Send + Sync + 'static,
    K: Keys + 'static,
{
    type Keys = K;
    type Factory = F;

    fn factory(&self) -> Self::Factory {
        self.factory.clone()
    }
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let root = std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(format!(
                ".sa-{}-{}",
                std::process::id(),
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[tokio::test]
async fn blocking_io_preserves_dispatch_span_attempt_and_result() {
    let subscriber = Context::default();
    let events = subscriber.events.records.clone();
    let identities = subscriber.identities.clone();
    async {
        let span = diagnostics::span("notes", 42);
        let expected = span.id().unwrap();
        let caller = std::thread::current().id();
        // Resolving the native factory is pure; injected envelopes cover credential I/O.
        let factory = SecureStore.factory();
        let (value, current, worker, selected) = native_io(move || {
            diagnostics::emit(Stage::RecordRead, Outcome::Ok, Details::default());
            Ok((
                37,
                tracing::Span::current().id().unwrap(),
                std::thread::current().id(),
                factory,
            ))
        })
        .instrument(span)
        .await
        .unwrap();
        assert_eq!(value, 37);
        assert_eq!(current, expected);
        assert_ne!(worker, caller);
        assert!(std::ptr::fn_addr_eq(
            selected,
            native as <SecureStore as EnvelopeFactory>::Factory,
        ));
        match native_io(selected).await {
            Ok(envelope) => assert!(envelope.root.is_absolute()),
            Err(error) => assert!(super::super::public_error(&error).is_some()),
        }
    }
    .with_subscriber(subscriber)
    .await;
    assert_eq!(events.lock().unwrap()[0].0, "record_read");
    let identities = identities.lock().unwrap();
    assert_eq!(identities.len(), 1);
    assert_eq!(
        identities[0].connection,
        diagnostics::connection_hash("notes")
    );
    assert_eq!(identities[0].epoch, 42);
    assert!(uuid::Uuid::parse_str(&identities[0].attempt).is_ok());
}

#[tokio::test]
async fn blocking_io_returns_operation_errors_and_sanitizes_panics() {
    let error =
        native_io(|| Err::<(), String>("OS secure store write failed (Win32 error 8)".into()))
            .await
            .unwrap_err();
    assert_eq!(error, "OS secure store write failed (Win32 error 8)");
    let error = native_io::<()>(|| panic!("synthetic blocking operation panic"))
        .await
        .unwrap_err();
    assert_eq!(error, "OS secure store unavailable");
}

#[tokio::test]
async fn injected_envelope_adapter_encrypts_rotates_cleans_and_clears() {
    let directory = Directory::new();
    let keys = MemoryKeys::default();
    let root = directory.0.join("credentials");
    let factory_root = root.clone();
    let factory_keys = keys.clone();
    let adapter = StorageAdapter::new(move || {
        Ok(Envelope {
            root: factory_root.clone(),
            keys: factory_keys.clone(),
        })
    });
    let subscriber = Context::default();
    let events = subscriber.events.records.clone();
    let identities = subscriber.identities.clone();
    async {
        let span = diagnostics::span("notes", 7);
        async {
            assert!(adapter.get("notes").await.unwrap().is_none());
            adapter.set("notes", "FIRST_TOKEN_SECRET").await.unwrap();
            adapter.set("notes", "SECOND_TOKEN_SECRET").await.unwrap();
            assert_eq!(
                adapter.get("notes").await.unwrap().as_deref(),
                Some("SECOND_TOKEN_SECRET")
            );
            adapter.set("other", "OTHER_TOKEN_SECRET").await.unwrap();
            let orphan = format!("v2.{}.{}", envelope::id("notes"), "ee".repeat(16));
            keys.set(&orphan, &[7; 32]).unwrap();
            adapter.cleanup().await.unwrap();
            assert!(keys.get(&orphan).unwrap().is_none());
            assert_eq!(
                adapter.get("notes").await.unwrap().as_deref(),
                Some("SECOND_TOKEN_SECRET")
            );
            adapter.clear("notes").await.unwrap();
            assert!(adapter.get("notes").await.unwrap().is_none());
            assert_eq!(
                adapter.get("other").await.unwrap().as_deref(),
                Some("OTHER_TOKEN_SECRET")
            );
        }
        .instrument(span)
        .await;
    }
    .with_subscriber(subscriber)
    .await;
    let events = events.lock().unwrap();
    for stage in ["key_write", "file_write", "retire", "decrypt", "cleanup"] {
        assert!(events.iter().any(|(seen, _)| seen == stage), "{stage}");
    }
    assert!(!format!("{events:?}").contains("SECRET"));
    let identities = identities.lock().unwrap();
    assert_eq!(identities.len(), events.len());
    assert!(identities.iter().all(|identity| identity == &identities[0]));
    assert_eq!(
        identities[0].connection,
        diagnostics::connection_hash("notes")
    );
    assert_eq!(identities[0].epoch, 7);
}

#[tokio::test]
async fn injected_factory_errors_cover_every_adapter_operation_without_native_keys() {
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = calls.clone();
    let adapter = StorageAdapter::new(move || {
        factory_calls.fetch_add(1, Ordering::SeqCst);
        Err::<Envelope<MemoryKeys>, String>("FACTORY_SECRET".into())
    });
    let subscriber = Context::default();
    let events = subscriber.events.records.clone();
    async {
        assert_eq!(adapter.get("notes").await.unwrap_err(), "FACTORY_SECRET");
        assert_eq!(
            adapter.set("notes", "TOKEN_SECRET").await.unwrap_err(),
            "FACTORY_SECRET"
        );
        assert_eq!(adapter.clear("notes").await.unwrap_err(), "FACTORY_SECRET");
        assert_eq!(adapter.cleanup().await.unwrap_err(), "FACTORY_SECRET");
    }
    .with_subscriber(subscriber)
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|(stage, _)| stage == "cleanup"));
    assert!(!format!("{events:?}").contains("SECRET"));
}

#[tokio::test]
async fn injected_key_failure_preserves_committed_credential_and_reports_safe_stage() {
    let directory = Directory::new();
    let keys = MemoryKeys::default();
    let root = directory.0.join("credentials");
    let factory_keys = keys.clone();
    let adapter = StorageAdapter::new(move || {
        Ok(Envelope {
            root: root.clone(),
            keys: factory_keys.clone(),
        })
    });
    let subscriber = Context::default();
    let events = subscriber.events.records.clone();
    async {
        let span = diagnostics::span("notes", 8);
        async {
            adapter.set("notes", "OLD_TOKEN_SECRET").await.unwrap();
            keys.fail.store(true, Ordering::SeqCst);
            assert_eq!(
                adapter.set("notes", "NEW_TOKEN_SECRET").await.unwrap_err(),
                "OS secure store write failed"
            );
            keys.fail.store(false, Ordering::SeqCst);
            assert_eq!(
                adapter.get("notes").await.unwrap().as_deref(),
                Some("OLD_TOKEN_SECRET")
            );
            keys.interrupt_clear.store(true, Ordering::SeqCst);
            assert!(adapter.clear("notes").await.is_err());
            keys.interrupt_clear.store(false, Ordering::SeqCst);
            adapter.cleanup().await.unwrap();
        }
        .instrument(span)
        .await;
    }
    .with_subscriber(subscriber)
    .await;
    let events = events.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|(stage, detail)| stage == "key_write" && detail.contains("secure_store_write"))
    );
    assert!(
        events
            .iter()
            .any(|(stage, detail)| stage == "cleanup" && detail.contains("secure_store_delete"))
    );
    assert!(!format!("{events:?}").contains("SECRET"));
}
