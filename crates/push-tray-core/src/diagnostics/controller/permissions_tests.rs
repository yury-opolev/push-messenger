use super::super::test_directory::TestDirectory;
use super::*;

#[test]
fn private_files_reject_links_or_non_files() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 4096, || 100, None).unwrap();
    handle
        .configure(Some(Config {
            level: super::super::Level::Verbose,
            until: 200,
        }))
        .unwrap();
    std::fs::create_dir(root.join("connections.jsonl")).unwrap();
    assert!(handle.copy("one", 10).is_err());
}

#[cfg(unix)]
#[test]
fn directory_and_file_permissions_are_private_and_broad_files_are_rejected() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 4096, || 100, None).unwrap();
    handle
        .lock()
        .directory
        .write("connections.jsonl", b"{}\n")
        .unwrap();
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let path = root.join("connections.jsonl");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        handle
            .lock()
            .directory
            .read("connections.jsonl", 4096)
            .is_err()
    );
}

#[cfg(windows)]
#[test]
fn private_windows_files_reject_an_added_everyone_read_ace() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 4096, || 100, None).unwrap();
    handle
        .lock()
        .directory
        .write("connections.jsonl", b"{}\n")
        .unwrap();
    assert!(
        handle
            .lock()
            .directory
            .read("connections.jsonl", 4096)
            .is_ok()
    );
    let output = std::process::Command::new("icacls")
        .arg(root.join("connections.jsonl"))
        .args(["/grant", "*S-1-1-0:R"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        handle
            .lock()
            .directory
            .read("connections.jsonl", 4096)
            .is_err()
    );
}

#[test]
fn private_directory_rejects_unknown_names_and_oversized_files() {
    let dir = TestDirectory::new();
    let directory = PrivateDirectory::open(&dir.path().join("diagnostics")).unwrap();
    assert!(directory.write("TOKEN_SECRET", b"secret").is_err());
    directory.write("connections.jsonl", b"12345").unwrap();
    assert!(directory.read("connections.jsonl", 4).is_err());
}

#[test]
fn cleanup_refuses_non_private_owned_temporary_files_without_reenabling_logging() {
    let dir = TestDirectory::new();
    let root = dir.path().join("diagnostics");
    let handle = Handle::open_with(&root, 4096, || 100, None).unwrap();
    handle
        .configure(Some(Config {
            level: super::super::Level::Verbose,
            until: 200,
        }))
        .unwrap();
    handle
        .lock()
        .directory
        .write("connections.jsonl", b"committed safe history")
        .unwrap();
    let temporary =
        super::tests::interrupted_write(&root, "connections.AAAAAAAAAAAAAAAAAAAAAA.tmp");
    #[cfg(windows)]
    {
        let output = std::process::Command::new("icacls")
            .arg(&temporary)
            .args(["/grant", "*S-1-1-0:R"])
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert!(handle.configure(None).is_err());
    assert!(handle.lock().until.is_none());
    assert!(!root.join("connections.jsonl").exists());
    assert!(temporary.exists());
}
