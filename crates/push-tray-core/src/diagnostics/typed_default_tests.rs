use super::test_directory::TestDirectory;
use super::*;
use push_mcp_connections::runtime::diagnostics::{Details, Outcome, Stage, emit};

#[test]
fn default_log_reads_numeric_fields_only_from_valid_typed_details() {
    let dir = TestDirectory::new();
    let path = dir.path().join("tray.log");
    let subscriber = tracing_subscriber::registry().with(Diagnostics::open(&path, 4096).unwrap());
    tracing::subscriber::with_default(subscriber, || {
        emit(
            Stage::KeyWrite,
            Outcome::Failed,
            Details {
                os_error: Some(8),
                ..Details::default()
            },
        );
        emit(
            Stage::TokenExchange,
            Outcome::Failed,
            Details {
                http_status: Some(400),
                oauth_code: Some(90009),
                ..Details::default()
            },
        );
        tracing::info!(
            event = "tray_diagnostic",
            stage = "refresh",
            outcome = "failed",
            detail = r#"{"http_status":401,"error_description":"TOKEN_SECRET"}"#
        );
    });
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains("key_write") && text.contains("failed"));
    assert!(text.contains("os_error=8") && text.contains("http_status=400"));
    assert!(text.contains("oauth_code=90009"));
    assert!(!text.contains("TOKEN_SECRET") && !text.contains("http_status=401"));
}

#[test]
fn default_log_rejects_stage_irrelevant_typed_details() {
    let dir = TestDirectory::new();
    let path = dir.path().join("tray.log");
    let subscriber = tracing_subscriber::registry().with(Diagnostics::open(&path, 4096).unwrap());
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(
            event = "tray_diagnostic",
            stage = "file_write",
            outcome = "failed",
            detail = r#"{"http_status":400}"#
        );
    });
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains("file_write"));
    assert!(!text.contains("http_status=400"));
}
