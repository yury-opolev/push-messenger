use super::super::test_directory::TestDirectory;
use super::*;
use push_mcp_connections::runtime::diagnostics::{Details, connection_hash};
use serde_json::json;
use std::time::{Duration, Instant};

/// How long a test waits for a file that something else holds.
const HELD_LIMIT: Duration = Duration::from_secs(5);

fn record(connection: &str, epoch: u64) -> Record {
    serde_json::from_value(json!({
        "timestamp": 100,
        "identity": {
            "connection": connection_hash(connection),
            "epoch": epoch,
            "attempt": "5de8e04c-23be-49c9-a17a-2421e8ea74f7"
        },
        "stage": "refresh",
        "outcome": "failed",
        "detail": {"http_status": 400, "oauth_code": 90009}
    }))
    .unwrap()
}

/// Writes `record`. The diagnostics try a file only once. On Windows something else, such as a
/// virus scanner, can hold the file that was written a moment ago. Then it cannot be replaced
/// (error 5) for about 50 ms, so this tries again. After a failure the files are as before, or
/// the rotated one is already whole.
fn write_record(handle: &Handle, record: &Record) {
    const HELD: &str = "encrypted credential file write failed (OS error 5)";
    let start = Instant::now();
    let mut result = handle.record(record);
    while result.as_ref().is_err_and(|error| error == HELD) && start.elapsed() < HELD_LIMIT {
        std::thread::sleep(Duration::from_millis(20));
        result = handle.record(record);
    }
    result.unwrap();
}

fn config(until: u64) -> Config {
    Config {
        level: super::super::Level::Verbose,
        until,
    }
}

#[test]
fn verbose_records_are_private_rotated_and_copied_per_connection() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 1100, || 100, None).unwrap();
    handle.configure(Some(config(200))).unwrap();
    for epoch in 0..6 {
        write_record(&handle, &record("CONNECTION_SECRET", epoch));
    }
    write_record(&handle, &record("other", 99));
    let text = handle.copy("CONNECTION_SECRET", 2).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert!(text.contains("\"epoch\":5"));
    assert!(!text.contains("SECRET") && !text.contains("\"epoch\":99"));
    for name in ["connections.jsonl", "connections.1.jsonl"] {
        assert!(std::fs::metadata(root.join(name)).unwrap().len() <= 1100);
    }
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
}

#[test]
fn disable_and_expiry_delete_both_files_and_stop_new_writes() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 1100, || 100, None).unwrap();
    handle.configure(Some(config(200))).unwrap();
    for epoch in 0..6 {
        write_record(&handle, &record("one", epoch));
    }
    assert!(root.join("connections.jsonl").exists());
    assert!(root.join("connections.1.jsonl").exists());
    handle.configure(None).unwrap();
    write_record(&handle, &record("one", 2));
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    handle.configure(Some(config(99))).unwrap();
    assert!(!handle.status().unwrap().enabled);
    assert!(
        handle
            .configure(Some(config(100 + MAX_SECONDS + 1)))
            .is_err()
    );
}

#[test]
fn copy_revalidates_records_and_never_exports_injected_provider_text() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 4096, || 100, None).unwrap();
    handle.configure(Some(config(200))).unwrap();
    let safe = serde_json::to_string(&record("one", 1)).unwrap();
    let hostile = safe.replace(
        "\"http_status\":400",
        "\"error_description\":\"TOKEN_SECRET\"",
    );
    handle
        .lock()
        .directory
        .write(
            "connections.jsonl",
            format!("{safe}\n{hostile}\n").as_bytes(),
        )
        .unwrap();
    let text = handle.copy("one", 10).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(!text.contains("TOKEN_SECRET"));
}

#[test]
fn invalid_numeric_and_identity_fields_are_never_written() {
    let dir = TestDirectory::new();
    let handle = Handle::open_with(&dir.path().join("diagnostics"), 4096, || 100, None).unwrap();
    handle.configure(Some(config(200))).unwrap();
    let mut invalid = record("one", 1);
    invalid.detail.http_status = Some(999);
    write_record(&handle, &invalid);
    invalid.detail = Details::default();
    invalid.identity.connection = "CONNECTION_SECRET".into();
    write_record(&handle, &invalid);
    assert!(handle.copy("one", 10).unwrap().is_empty());
}

#[test]
fn idle_expiration_task_removes_files_without_events_or_status_calls() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open(&root, None).unwrap();
    handle
        .configure(Some(config(push_mcp_connections::runtime::now() + 1)))
        .unwrap();
    write_record(&handle, &record("one", 1));
    handle
        .lock()
        .directory
        .write("connections.1.jsonl", b"{}\n")
        .unwrap();
    assert!(root.join("connections.jsonl").exists());
    let interrupted = interrupted_write(&root, "connections.AAAAAAAAAAAAAAAAAAAAAA.tmp");
    let timeout = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while (root.join("connections.jsonl").exists()
        || root.join("connections.1.jsonl").exists()
        || interrupted.exists())
        && std::time::Instant::now() < timeout
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!root.join("connections.jsonl").exists());
    assert!(!root.join("connections.1.jsonl").exists());
    assert!(!interrupted.exists());
}

#[test]
fn production_size_rotates_before_exceeding_five_mebibytes() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open(&root, None).unwrap();
    handle.enable_24_hours().unwrap();
    let safe = format!("{}\n", serde_json::to_string(&record("one", 1)).unwrap());
    let bytes = safe.repeat(VERBOSE_BYTES / safe.len());
    handle
        .lock()
        .directory
        .write("connections.jsonl", bytes.as_bytes())
        .unwrap();
    write_record(&handle, &record("one", 2));
    assert_eq!(
        std::fs::metadata(root.join("connections.1.jsonl"))
            .unwrap()
            .len(),
        bytes.len() as u64
    );
    assert!(
        std::fs::metadata(root.join("connections.jsonl"))
            .unwrap()
            .len()
            < safe.len() as u64 * 2
    );
    let text = handle.copy("one", 1).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("\"epoch\":2"));
}

#[test]
fn record_and_copy_reject_stage_irrelevant_fields_including_false_timeout() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 4096, || 100, None).unwrap();
    handle.configure(Some(config(200))).unwrap();
    let mut unrelated = record("one", 1);
    unrelated.stage = push_mcp_connections::runtime::diagnostics::Stage::FileWrite;
    write_record(&handle, &unrelated);
    assert!(handle.copy("one", 10).unwrap().is_empty());
    unrelated.detail = Details {
        timed_out: Some(false),
        ..Details::default()
    };
    let injected = serde_json::to_vec(&unrelated).unwrap();
    handle
        .lock()
        .directory
        .write("connections.jsonl", &injected)
        .unwrap();
    assert!(handle.copy("one", 10).unwrap().is_empty());
}

#[test]
fn unexpired_committed_history_survives_restarting_with_the_effective_config() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 1100, || 100, Some(config(200))).unwrap();
    for epoch in 0..6 {
        write_record(&handle, &record("one", epoch));
    }
    let current = std::fs::read(root.join("connections.jsonl")).unwrap();
    let previous = std::fs::read(root.join("connections.1.jsonl")).unwrap();
    let before = handle.copy("one", 10).unwrap();
    drop(handle);
    let restarted = Handle::open_with(&root, 1100, || 100, Some(config(200))).unwrap();
    assert_eq!(restarted.copy("one", 10).unwrap(), before);
    assert_eq!(
        std::fs::read(root.join("connections.jsonl")).unwrap(),
        current
    );
    assert_eq!(
        std::fs::read(root.join("connections.1.jsonl")).unwrap(),
        previous
    );
}

pub(super) fn interrupted_write(root: &Path, name: &str) -> std::path::PathBuf {
    let path = root.join(name);
    let staging = root.with_file_name("interrupted-fixture");
    let private = PrivateDirectory::open(&staging).unwrap();
    private
        .write("connections.jsonl", b"interrupted synthetic history")
        .unwrap();
    std::fs::rename(staging.join("connections.jsonl"), &path).unwrap();
    std::fs::remove_dir(staging).unwrap();
    path
}

#[test]
fn interrupted_write_fixture_retains_private_security_after_rename() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let private = PrivateDirectory::open(&root).unwrap();
    let temporary = interrupted_write(&root, "connections.AAAAAAAAAAAAAAAAAAAAAA.tmp");
    std::fs::rename(temporary, root.join("connections.jsonl")).unwrap();
    assert_eq!(
        private.read("connections.jsonl", 4096).unwrap().unwrap(),
        b"interrupted synthetic history"
    );
}

#[test]
fn disable_removes_owned_temporary_history_without_broad_deletion() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 4096, || 100, None).unwrap();
    handle.configure(Some(config(200))).unwrap();
    let current = interrupted_write(&root, "connections.AAAAAAAAAAAAAAAAAAAAAA.tmp");
    let previous = interrupted_write(&root, "connections.1.AAAAAAAAAAAAAAAAAAAAAA.tmp");
    let unrelated = interrupted_write(&root, "notes.AAAAAAAAAAAAAAAAAAAAAA.tmp");
    handle.configure(None).unwrap();
    assert!(!current.exists() && !previous.exists());
    assert!(unrelated.exists());
}
