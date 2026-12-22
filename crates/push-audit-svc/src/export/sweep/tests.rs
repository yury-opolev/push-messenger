use std::fs;
use std::path::{Path, PathBuf};

use super::*;

const OLD: &str = "00000000-0000-0000-0000-00000000000a";
const FRESH: &str = "00000000-0000-0000-0000-00000000000b";

fn now() -> Timestamp {
    Timestamp("2026-12-21T12:00:00Z".parse().unwrap())
}

/// A package folder `<parent>/<name>` whose `package.json` says `id` expires at `expires_at`.
fn package(parent: &Path, name: &str, id: &str, expires_at: &str) -> PathBuf {
    let folder = parent.join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("records.jsonl"), "{}\n").unwrap();
    let meta =
        format!(r#"{{"export_id":"{id}","expires_at":"{expires_at}","label":"Confidential"}}"#);
    fs::write(folder.join("package.json"), meta).unwrap();
    folder
}

#[test]
fn only_a_package_past_its_expiry_is_deleted_wherever_it_lies_under_the_target() {
    let root = tempfile::tempdir().unwrap();
    let old = package(root.path(), OLD, OLD, "2026-12-01T00:00:00Z");
    let nested = package(
        &root.path().join("case-1"),
        OLD,
        OLD,
        "2026-12-21T12:00:00Z",
    );
    let fresh = package(root.path(), FRESH, FRESH, "2027-01-01T00:00:00Z");

    let removed = sweep(root.path(), now());

    assert_eq!(removed.len(), 2);
    assert!(!old.exists() && !nested.exists());
    assert!(fresh.exists());
    assert!(root.path().join("case-1").exists());
}

#[test]
fn a_folder_that_is_not_a_finished_package_is_never_touched() {
    let root = tempfile::tempdir().unwrap();
    let unfinished = root.path().join(OLD);
    fs::create_dir_all(&unfinished).unwrap();
    fs::write(unfinished.join("records.jsonl"), "{}\n").unwrap();
    let renamed = package(root.path(), "notes", OLD, "2020-01-01T00:00:00Z");
    let garbage = root.path().join(FRESH);
    fs::create_dir_all(&garbage).unwrap();
    fs::write(garbage.join("package.json"), "not json").unwrap();

    let removed = sweep(root.path(), now());

    assert!(removed.is_empty());
    assert!(unfinished.exists() && renamed.exists() && garbage.exists());
}

#[test]
fn a_target_that_does_not_exist_has_nothing_to_sweep() {
    let root = tempfile::tempdir().unwrap();

    assert!(sweep(&root.path().join("missing"), now()).is_empty());
}

#[test]
fn only_local_directories_are_swept_and_blob_targets_are_left_to_their_lifecycle_rule() {
    let targets = [
        "/var/push-audit-exports".to_string(),
        "blob://account/container/exports".to_string(),
        "s3://bucket".to_string(),
    ];

    let roots = local_roots(&targets);

    assert_eq!(roots, [PathBuf::from("/var/push-audit-exports")]);
}

#[tokio::test]
async fn the_started_sweep_deletes_an_expired_package_and_stops_on_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let old = package(root.path(), OLD, OLD, "2020-01-01T00:00:00Z");
    let shutdown = CancellationToken::new();

    start(&[root.path().to_str().unwrap().to_string()], &shutdown);
    for _ in 0..100 {
        if !old.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    shutdown.cancel();

    assert!(!old.exists());
}
