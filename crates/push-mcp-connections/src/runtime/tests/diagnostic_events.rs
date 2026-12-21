use super::*;
use tracing::instrument::WithSubscriber;

static CALLSITE_GUARDS: std::sync::OnceLock<(tracing::Dispatch, tracing::Dispatch)> =
    std::sync::OnceLock::new();

#[derive(Clone)]
pub(in crate::runtime) struct Events {
    pub(in crate::runtime) records: Arc<Mutex<Vec<(String, String)>>>,
    spans: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    next: Arc<std::sync::atomic::AtomicU64>,
    _callsite_guard: &'static (tracing::Dispatch, tracing::Dispatch),
}

impl Default for Events {
    fn default() -> Self {
        Self {
            records: Arc::default(),
            spans: Arc::default(),
            next: Arc::default(),
            // Two live no-op registrations avoid the single-dispatch path even between captures.
            _callsite_guard: CALLSITE_GUARDS.get_or_init(|| {
                (
                    tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()),
                    tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()),
                )
            }),
        }
    }
}

#[derive(Default)]
struct EventFields {
    stage: Option<String>,
    detail: Option<String>,
}

#[derive(Default)]
struct SpanFields(BTreeMap<String, String>);

impl tracing::field::Visit for SpanFields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if ["connection", "attempt"].contains(&field.name()) {
            self.0.insert(field.name().into(), value.into());
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "epoch" {
            self.0.insert("epoch".into(), value.to_string());
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.record_str(field, &format!("{value:?}"));
    }
}

impl tracing::field::Visit for EventFields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "stage" => self.stage = Some(value.into()),
            "detail" => self.detail = Some(value.into()),
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

impl tracing::Subscriber for Events {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut fields = SpanFields::default();
        attributes.record(&mut fields);
        lock(&self.spans).push(fields.0);
        tracing::span::Id::from_u64(self.next.fetch_add(1, Ordering::SeqCst) + 1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = EventFields::default();
        event.record(&mut fields);
        if let Some(stage) = fields.stage {
            lock(&self.records).push((stage, fields.detail.unwrap_or_default()));
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn producer_spans_keep_private_identity_and_independent_attempts_with_event_details() {
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    let spans = subscriber.spans.clone();
    tracing::subscriber::with_default(subscriber, || {
        for epoch in [7, 8] {
            diagnostics::span("CONNECTION_SECRET", epoch).in_scope(|| {
                diagnostics::emit(
                    diagnostics::Stage::Refresh,
                    diagnostics::Outcome::Failed,
                    diagnostics::Details {
                        http_status: Some(400),
                        oauth_code: Some(90009),
                        ..diagnostics::Details::default()
                    },
                );
            });
        }
    });
    let spans = lock(&spans);
    assert_eq!(spans.len(), 2);
    assert_eq!(
        spans[0]["connection"],
        diagnostics::connection_hash("CONNECTION_SECRET")
    );
    assert_eq!(spans[0]["epoch"], "7");
    assert_eq!(spans[1]["epoch"], "8");
    assert_ne!(spans[0]["attempt"], spans[1]["attempt"]);
    for span in spans.iter() {
        assert!(uuid::Uuid::parse_str(&span["attempt"]).is_ok());
    }
    let records = lock(&records);
    assert_eq!(records.len(), 2);
    for (stage, detail) in records.iter() {
        let detail: Value = serde_json::from_str(detail).unwrap();
        assert_eq!(stage, "refresh");
        assert_eq!(detail["http_status"], 400);
        assert_eq!(detail["oauth_code"], 90009);
    }
    assert!(!format!("{spans:?}{records:?}").contains("CONNECTION_SECRET"));
}

#[test]
fn scoped_events_capture_a_callsite_first_registered_on_an_uncaptured_thread() {
    fn cold_event() {
        tracing::info!(event = "tray_diagnostic", stage = "callback", detail = "{}");
    }
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    tracing::subscriber::with_default(subscriber, || {
        std::thread::spawn(cold_event).join().unwrap();
        cold_event();
    });
    assert_eq!(
        *lock(&records),
        vec![("callback".to_owned(), "{}".to_owned())]
    );
}

#[tokio::test]
async fn refused_refresh_records_safe_provider_details_without_description() {
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    async {
        let server = server().await;
        let manager = manager(&server.fake, Arc::default()).await;
        manager.action("notes", Action::SignIn).await.unwrap();
        server.fake.bad_refresh.store(true, Ordering::SeqCst);
        assert!(manager.action("notes", Action::Refresh).await.is_err());
        manager.shutdown();
    }
    .with_subscriber(subscriber)
    .await;
    let records = lock(&records);
    let refresh = records
        .iter()
        .find(|(stage, detail)| stage == "refresh" && detail.contains("invalid_grant"));
    assert!(
        refresh.is_some(),
        "refused refresh must record provider detail"
    );
    let detail: Value = serde_json::from_str(&refresh.unwrap().1).unwrap();
    assert_eq!(detail["http_status"], 400);
    assert!(!format!("{records:?}").contains("SECRET"));
}

#[tokio::test]
async fn unauthorized_upstream_requests_record_each_http_refusal() {
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    async {
        let server = server().await;
        let manager = manager(&server.fake, Arc::default()).await;
        manager.action("notes", Action::SignIn).await.unwrap();
        server.fake.reject_always.store(true, Ordering::SeqCst);
        assert!(
            roundtrip(&manager, Arc::default(), initialize(1))
                .await
                .is_err()
        );
        manager.shutdown();
    }
    .with_subscriber(subscriber)
    .await;
    let records = lock(&records);
    let refused = records
        .iter()
        .filter(|(stage, detail)| {
            stage == "upstream_request"
                && serde_json::from_str::<Value>(detail).unwrap()["http_status"] == 401
        })
        .count();
    assert_eq!(
        refused, 2,
        "both upstream 401 responses must be diagnosable"
    );
    assert!(!format!("{records:?}").contains("SECRET"));
}

#[tokio::test]
async fn failed_persistence_records_safe_os_error_for_the_attempt() {
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    async {
        let server = server().await;
        let store = Arc::new(MemoryStore::default());
        let manager = manager(&server.fake, store.clone()).await;
        *lock(&store.write_error) = Some("OS secure store write failed (Win32 error 8)");
        assert!(manager.action("notes", Action::SignIn).await.is_err());
        manager.shutdown();
    }
    .with_subscriber(subscriber)
    .await;
    let records = lock(&records);
    let persisted = records.iter().find(|(stage, detail)| {
        stage == "re_save" && serde_json::from_str::<Value>(detail).unwrap()["os_error"] == 8
    });
    assert!(
        persisted.is_some(),
        "persistence failures must carry their safe numeric code"
    );
    assert!(!format!("{records:?}").contains("SECRET"));
}

#[tokio::test]
async fn changed_binding_is_identified_without_exposing_the_credential() {
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    async {
        let first = server().await;
        let second = server().await;
        let store = Arc::new(MemoryStore::default());
        let old = manager(&first.fake, store.clone()).await;
        old.action("notes", Action::SignIn).await.unwrap();
        old.shutdown();
        let changed = manager(&second.fake, store).await;
        assert_eq!(changed.statuses()[0].state, State::NeedsSignIn);
        changed.shutdown();
    }
    .with_subscriber(subscriber)
    .await;
    let records = lock(&records);
    assert!(
        records.iter().any(|(stage, _)| stage == "binding_check"),
        "failed silent restore must identify the binding stage"
    );
    assert!(!format!("{records:?}").contains("SECRET"));
}

#[tokio::test]
async fn callback_without_pending_attempt_records_only_its_typed_outcome() {
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    async {
        let server = server().await;
        let manager = manager(&server.fake, Arc::default()).await;
        assert_eq!(
            manager.callback_outcome("com.example.app://auth?state=STATE_SECRET&code=CODE_SECRET"),
            crate::CallbackOutcome::NoPending
        );
        manager.shutdown();
    }
    .with_subscriber(subscriber)
    .await;
    let records = lock(&records);
    assert!(
        records.iter().any(|(stage, detail)| {
            stage == "callback"
                && serde_json::from_str::<Value>(detail).unwrap()["callback_outcome"]
                    == "no_pending"
        }),
        "callback outcome must be useful without logging callback values"
    );
    assert!(!format!("{records:?}").contains("SECRET"));
}

#[tokio::test]
async fn upstream_timeout_records_the_elapsed_duration_and_timeout_kind() {
    let subscriber = Events::default();
    let records = subscriber.records.clone();
    async {
        let server = server().await;
        let manager = manager(&server.fake, Arc::default()).await;
        manager.action("notes", Action::SignIn).await.unwrap();
        server.fake.request_gate.arm();
        let connection = &manager.connections["notes"];
        let epoch = lock(&connection.session).epoch.clone();
        let (sender, _receiver) = mpsc::channel(8);
        let result = manager
            .forward(connection, &epoch, Arc::default(), &initialize(1), &sender)
            .await;
        server.fake.request_gate.release.notify_one();
        assert!(result.is_err());
        manager.shutdown();
    }
    .with_subscriber(subscriber)
    .await;
    let records = lock(&records);
    assert!(
        records.iter().any(|(stage, detail)| {
            let detail: Value = serde_json::from_str(detail).unwrap();
            stage == "upstream_request"
                && detail["timed_out"] == true
                && detail["elapsed_ms"]
                    .as_u64()
                    .is_some_and(|elapsed| elapsed >= 29_000)
        }),
        "upstream timeout must state its kind and elapsed duration"
    );
}

#[tokio::test]
async fn oidc_fallback_refresh_failure_and_second_401_fail_closed() {
    for bad_refresh in [true, false] {
        let s = server().await;
        s.fake.oidc_only.store(true, Ordering::SeqCst);
        let m = manager(&s.fake, Arc::default()).await;
        m.action("notes", Action::SignIn).await.unwrap();
        s.fake.bad_refresh.store(bad_refresh, Ordering::SeqCst);
        s.fake.reject_always.store(true, Ordering::SeqCst);
        assert!(
            roundtrip(&m, Arc::default(), initialize(1))
                .await
                .unwrap_err()
                .contains("needs sign-in")
        );
        assert_eq!(s.fake.refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(m.statuses()[0].state, State::NeedsSignIn);
        assert!(
            !serde_json::to_string(&m.link())
                .unwrap()
                .contains("SECRET_MUST_NOT_LEAK")
        );
        m.shutdown();
    }
}
