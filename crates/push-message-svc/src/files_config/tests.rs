use std::collections::HashMap;

use push_media::files::{Decision, DenyReason, detect};

use super::*;

const PDF: &[u8] = b"%PDF-1.7\n";

/// A DOS header whose PE offset points at the signature right after it.
fn executable() -> Vec<u8> {
    let mut head = vec![0; 0x44];
    head[..2].copy_from_slice(b"MZ");
    head[0x3C] = 0x40;
    head[0x40..].copy_from_slice(b"PE\0\0");
    head
}

fn config(variables: &[(&str, &str)]) -> Result<FilesConfig, ConfigError> {
    let map: HashMap<String, String> = variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    FilesConfig::from_lookup(&|name| map.get(name).cloned())
}

fn refused(variables: &[(&str, &str)]) -> &'static str {
    match config(variables) {
        Err(ConfigError::Invalid { name, .. }) => name,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

const OBJECT_STORE: [(&str, &str); 3] = [
    ("PUSH_ATTACHMENT_STORE", "object-store"),
    ("PUSH_ATTACHMENT_STORE_URL", "file:///var/lib/push"),
    ("PUSH_ATTACHMENT_ALLOW_UNENCRYPTED", "true"),
];

#[test]
fn the_defaults_are_the_documented_ones() {
    let files = config(&[]).unwrap();
    assert_eq!(files, FilesConfig::default());
    assert!(!files.enabled && files.require_upload_digest);
    assert_eq!(files.max_bytes, 25 * MIB);
    assert_eq!(files.storage.bytes_per_user, 2048 * MIB);
    assert_eq!(files.storage.file_bytes_per_day, 100 * MIB);
    assert_eq!(files.max_concurrent_uploads, 2);
    assert_eq!(files.hash_blocklist, None);
    assert_eq!(files.policy.decide(&detect(PDF)), Decision::Allow);
    assert_eq!(
        files.policy.decide(&detect(&executable())),
        Decision::Deny(DenyReason::AlwaysDenied)
    );
}

#[test]
fn the_largest_file_stays_within_one_byte_and_two_hundred_fifty_mebibytes() {
    for value in ["0", "262144001", "big"] {
        assert_eq!(
            refused(&[("PUSH_ATTACHMENT_MAX_FILE_BYTES", value)]),
            "PUSH_ATTACHMENT_MAX_FILE_BYTES"
        );
    }
    let with = |value: &'static str| {
        let mut variables = OBJECT_STORE.to_vec();
        variables.push(("PUSH_ATTACHMENT_MAX_FILE_BYTES", value));
        config(&variables).unwrap().max_bytes
    };
    assert_eq!(with("262144000"), 250 * MIB);
    assert_eq!(with("104857601"), 100 * MIB + 1);
    assert_eq!(with("1"), 1);
}

#[test]
fn more_than_one_hundred_mebibytes_waits_for_audit_to_stream_its_copies() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("audit.json");
    let configured = |attachments: &str| {
        let text = format!(r#"{{"enabled":true,"attachments":"{attachments}"}}"#);
        std::fs::write(&path, text).unwrap();
        let mut variables = OBJECT_STORE.to_vec();
        variables.push(("PUSH_ATTACHMENT_MAX_FILE_BYTES", "262144000"));
        variables.push((push_audit::CONFIG_FILE_VARIABLE, path.to_str().unwrap()));
        config(&variables)
    };
    assert!(configured("hash").is_ok());
    assert!(configured("metadata").is_ok());
    assert!(matches!(
        configured("bytes"),
        Err(ConfigError::Invalid {
            name: "PUSH_ATTACHMENT_MAX_FILE_BYTES",
            ..
        })
    ));
}

#[test]
fn the_postgres_byte_store_caps_files_at_twenty_five_mebibytes() {
    let at_most = [("PUSH_ATTACHMENT_MAX_FILE_BYTES", "26214400")];
    assert_eq!(config(&at_most).unwrap().max_bytes, 25 * MIB);
    for store in [&[][..], &[("PUSH_ATTACHMENT_STORE", "postgres")][..]] {
        let mut variables = store.to_vec();
        variables.push(("PUSH_ATTACHMENT_MAX_FILE_BYTES", "26214401"));
        assert_eq!(refused(&variables), "PUSH_ATTACHMENT_MAX_FILE_BYTES");
    }
}

#[test]
fn files_per_message_stay_within_one_and_the_domain_limit() {
    assert_eq!(config(&[]).unwrap().max_per_message, 10);
    let with = |value| config(&[("PUSH_ATTACHMENT_FILES_MAX_PER_MESSAGE", value)]);
    assert_eq!(with("1").unwrap().max_per_message, 1);
    assert_eq!(with("20").unwrap().max_per_message, 20);
    for value in ["0", "21", "many"] {
        assert!(
            matches!(with(value), Err(ConfigError::Invalid { name, .. })
            if name == "PUSH_ATTACHMENT_FILES_MAX_PER_MESSAGE"),
            "{value}"
        );
    }
}

#[test]
fn the_daily_file_bytes_never_go_below_one_file() {
    let limits = |day: &'static str| {
        config(&[
            ("PUSH_ATTACHMENT_MAX_FILE_BYTES", "1000"),
            ("PUSH_ATTACHMENT_FILE_BYTES_PER_DAY", day),
        ])
    };
    assert_eq!(limits("1000").unwrap().storage.file_bytes_per_day, 1000);
    assert!(
        matches!(limits("999"), Err(ConfigError::Invalid { name, .. })
        if name == "PUSH_ATTACHMENT_FILE_BYTES_PER_DAY")
    );
    let derived = config(&[("PUSH_ATTACHMENT_MAX_FILE_BYTES", "1000")]).unwrap();
    assert_eq!(derived.storage.file_bytes_per_day, 4000);
}

#[test]
fn an_unknown_group_or_policy_is_refused_by_name() {
    assert_eq!(
        refused(&[("PUSH_ATTACHMENT_FILES_ALLOW", "pdf,spreadsheets")]),
        "PUSH_ATTACHMENT_FILES_ALLOW"
    );
    assert_eq!(
        refused(&[("PUSH_ATTACHMENT_FILES_DENY", "nope")]),
        "PUSH_ATTACHMENT_FILES_DENY"
    );
    assert_eq!(
        refused(&[("PUSH_ATTACHMENT_FILES_ALWAYS_DENY", "nope")]),
        "PUSH_ATTACHMENT_FILES_ALWAYS_DENY"
    );
    assert_eq!(
        refused(&[("PUSH_ATTACHMENT_FILES_POLICY", "everything")]),
        "PUSH_ATTACHMENT_FILES_POLICY"
    );
    assert_eq!(
        refused(&[("PUSH_ATTACHMENT_FILES_ENABLED", "yes")]),
        "PUSH_ATTACHMENT_FILES_ENABLED"
    );
}

#[test]
fn the_policy_follows_its_mode_and_lists() {
    let deny_pdf = config(&[
        ("PUSH_ATTACHMENT_FILES_POLICY", "denylist"),
        ("PUSH_ATTACHMENT_FILES_DENY", " pdf , "),
    ])
    .unwrap();
    assert_eq!(
        deny_pdf.policy.decide(&detect(PDF)),
        Decision::Deny(DenyReason::Denied)
    );
    let override_exe = config(&[
        (
            "PUSH_ATTACHMENT_FILES_ALLOW",
            "application/vnd.microsoft.portable-executable",
        ),
        ("PUSH_ATTACHMENT_FILES_OVERRIDE_ALWAYS_DENY", "true"),
    ])
    .unwrap();
    assert_eq!(
        override_exe.policy.decide(&detect(&executable())),
        Decision::Allow
    );
}

#[test]
fn the_remaining_storage_is_what_the_quota_leaves() {
    let files = config(&[("PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES", "100")]).unwrap();
    assert_eq!(files.quota_remaining(30), Some(70));
    assert_eq!(files.quota_remaining(100), Some(0));
    assert_eq!(files.quota_remaining(130), Some(0));
    let unlimited = config(&[("PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES", "0")]).unwrap();
    assert_eq!(unlimited.quota_remaining(30), None);
}

#[test]
fn the_blocklist_file_and_concurrency_are_read() {
    let files = config(&[
        ("PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE", " /etc/push/blocked "),
        ("PUSH_ATTACHMENT_HASH_BLOCKLIST_RELOAD_SECONDS", "5"),
        ("PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS", "3"),
        ("PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST", "false"),
    ])
    .unwrap();
    assert_eq!(
        files.hash_blocklist,
        Some(PathBuf::from("/etc/push/blocked"))
    );
    assert_eq!(files.blocklist_reload, Duration::from_secs(5));
    assert_eq!(
        (files.max_concurrent_uploads, files.require_upload_digest),
        (3, false)
    );
    for (name, value) in [
        ("PUSH_ATTACHMENT_HASH_BLOCKLIST_RELOAD_SECONDS", "0"),
        ("PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS", "65"),
    ] {
        assert_eq!(refused(&[(name, value)]), name);
    }
}
