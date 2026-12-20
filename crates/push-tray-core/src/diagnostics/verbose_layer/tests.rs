use super::super::test_directory::TestDirectory;
use super::*;
use push_mcp_connections::runtime::diagnostics::{Details, Outcome, Stage, emit, span};
use tracing_subscriber::prelude::*;

#[test]
fn typed_events_copy_only_safe_records_from_their_attempt_span() {
    let dir = TestDirectory::new();
    let handle = Handle::open(&dir.path().join("diagnostics"), None).unwrap();
    handle.enable_24_hours().unwrap();
    let subscriber = tracing_subscriber::registry().with(VerboseLayer {
        handle: handle.clone(),
    });
    tracing::subscriber::with_default(subscriber, || {
        let attempt = span("CONNECTION_SECRET", 17);
        let _entered = attempt.enter();
        emit(
            Stage::TokenExchange,
            Outcome::Failed,
            Details::provider(
                &serde_json::json!({
                    "error_codes": [90009],
                    "error_description": "TOKEN_SECRET STATE_SECRET",
                    "code": "CODE_SECRET"
                }),
                400,
            ),
        );
        tracing::info!(
            event = "tray_diagnostic",
            stage = "refresh",
            outcome = "failed",
            detail = r#"{"error_description":"TOKEN_SECRET"}"#
        );
        tracing::info!(
            event = "tray_diagnostic",
            stage = "STAGE_SECRET",
            outcome = "failed",
            detail = "{}"
        );
    });
    let text = handle.copy("CONNECTION_SECRET", 10).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("\"epoch\":17"));
    assert!(text.contains("\"http_status\":400"));
    assert!(!text.contains("SECRET"));
    let record: push_mcp_connections::runtime::diagnostics::Record =
        serde_json::from_str(text.trim()).unwrap();
    assert!(record.valid());
}

#[test]
fn arbitrary_spans_or_events_cannot_inject_identity_or_provider_values() {
    let dir = TestDirectory::new();
    let handle = Handle::open(&dir.path().join("diagnostics"), None).unwrap();
    handle.enable_24_hours().unwrap();
    let subscriber = tracing_subscriber::registry().with(VerboseLayer {
        handle: handle.clone(),
    });
    tracing::subscriber::with_default(subscriber, || {
        let invalid = tracing::info_span!(
            "connection_attempt",
            connection = "CONNECTION_SECRET",
            epoch = 1,
            attempt = "ATTEMPT_SECRET"
        );
        let _entered = invalid.enter();
        emit(Stage::Refresh, Outcome::Failed, Details::default());
        tracing::info!(
            event = "TOKEN_SECRET",
            stage = "refresh",
            outcome = "failed",
            detail = "{}"
        );
    });
    assert!(handle.copy("CONNECTION_SECRET", 10).unwrap().is_empty());
}

#[test]
fn emit_rejects_stage_irrelevant_details_before_any_subscriber_sees_them() {
    use super::super::{Diagnostics, test_directory::TestDirectory};
    let dir = TestDirectory::new();
    let path = dir.path().join("tray.log");
    let handle = Handle::open(&dir.path().join("diagnostics"), None).unwrap();
    handle.enable_24_hours().unwrap();
    let subscriber = tracing_subscriber::registry()
        .with(Diagnostics::open(&path, 4096).unwrap())
        .with(VerboseLayer {
            handle: handle.clone(),
        });
    tracing::subscriber::with_default(subscriber, || {
        let attempt = span("one", 1);
        let _entered = attempt.enter();
        emit(
            Stage::FileWrite,
            Outcome::Failed,
            Details {
                http_status: Some(400),
                ..Details::default()
            },
        );
    });
    assert!(std::fs::read_to_string(path).unwrap().is_empty());
    assert!(handle.copy("one", 10).unwrap().is_empty());
}
