use super::*;
use crate::runtime::diagnostics::Details;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let root = std::env::current_dir().unwrap().join(format!(
            ".credential-io-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn isolated_file_write_failure_returns_checked_os_code_without_path_or_text() {
    let directory = Directory::new();
    let path = directory.0.join("MISSING_SECRET").join("TOKEN_SECRET");
    let expected = fs::write(&path, b"synthetic")
        .unwrap_err()
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        .unwrap();
    let error = write(&path, b"synthetic").unwrap_err();
    assert_eq!(Details::storage(&error).os_error, Some(expected));
    assert_eq!(super::super::public_error(&error), Some(error.as_str()));
    assert_eq!(
        error,
        format!("encrypted credential file write failed (OS error {expected})")
    );
    assert!(!error.contains("SECRET"));
    assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 0);
}

#[test]
fn deletion_failure_keeps_checked_os_code_without_system_error_description() {
    let directory = Directory::new();
    let path = directory.0.join("DIRECTORY_SECRET");
    fs::create_dir(&path).unwrap();
    let expected = fs::remove_file(&path)
        .unwrap_err()
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        .unwrap();
    let error = remove(&path).unwrap_err();
    assert_eq!(Details::storage(&error).os_error, Some(expected));
    assert_eq!(
        error,
        format!("encrypted credential file deletion failed (OS error {expected})")
    );
    assert!(!error.contains("SECRET"));
}

#[test]
fn checked_file_suffix_preserves_damaged_record_recovery() {
    let error = "encrypted credential file unreadable; sign in again (OS error 8)";
    assert_eq!(super::super::public_error(error), Some(error));
    assert!(super::super::invalid_record(error));
    assert_eq!(Details::storage(error).os_error, Some(8));
    assert!(!super::super::invalid_record(
        "encrypted credential file write failed (OS error 8)"
    ));
}

#[test]
fn malformed_or_untrusted_file_suffixes_are_never_public_or_decoded() {
    for code in [
        "",
        "+8",
        "-8",
        " 8",
        "8 ",
        "8TOKEN_SECRET",
        "4294967296",
        "8)\nTOKEN_SECRET",
    ] {
        let error = format!("encrypted credential file write failed (OS error {code})");
        assert!(super::super::public_error(&error).is_none(), "{code}");
        assert!(Details::storage(&error).os_error.is_none(), "{code}");
    }
    let unknown = "TOKEN_SECRET (OS error 8)";
    assert!(super::super::public_error(unknown).is_none());
    assert!(Details::storage(unknown).os_error.is_none());
}

#[test]
fn formatting_discards_unchecked_negative_codes_and_dynamic_error_text() {
    let message = "encrypted credential file write failed";
    for error in [
        std::io::Error::other("TOKEN_SECRET"),
        std::io::Error::from_raw_os_error(-1),
    ] {
        assert_eq!(io_error(message, error), message);
    }
    assert_eq!(
        io_error(message, std::io::Error::from_raw_os_error(8)),
        format!("{message} (OS error 8)")
    );
}
