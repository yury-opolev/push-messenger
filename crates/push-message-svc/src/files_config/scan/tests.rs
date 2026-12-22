use std::collections::HashMap;

use super::*;

fn config(variables: &[(&str, &str)]) -> Result<ScanConfig, ConfigError> {
    let map: HashMap<String, String> = variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    ScanConfig::from_lookup(&|name| map.get(name).cloned())
}

fn refused(variables: &[(&str, &str)]) -> &'static str {
    match config(variables) {
        Err(ConfigError::Invalid { name, .. }) => name,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

const HOOK: [(&str, &str); 2] = [
    ("PUSH_ATTACHMENT_SCAN_MODE", "hook"),
    ("PUSH_ATTACHMENT_SCAN_URL", "https://scanner.example/scan"),
];

#[test]
fn nothing_is_scanned_by_default() {
    let scan = config(&[]).unwrap();
    assert_eq!(scan, ScanConfig::default());
    assert_eq!(scan.mode, ScanMode::None);
    assert_eq!((scan.retries, scan.concurrency), (2, 2));
    assert_eq!(scan.timeout, Duration::from_secs(120));
    assert_eq!(scan.quarantine_retention, Duration::ZERO);
    assert!(!scan.scans(AttachmentKind::File) && !scan.scans(AttachmentKind::Image));
}

#[test]
fn a_hook_scans_files_and_images_only_when_asked() {
    let files = config(&HOOK).unwrap();
    assert!(files.scans(AttachmentKind::File));
    assert!(!files.scans(AttachmentKind::Image));
    let both = [&HOOK[..], &[("PUSH_ATTACHMENT_SCAN_IMAGES", "true")]].concat();
    assert!(config(&both).unwrap().scans(AttachmentKind::Image));
}

#[test]
fn every_setting_is_read() {
    let all = [
        &HOOK[..],
        &[
            ("PUSH_ATTACHMENT_SCAN_TOKEN", " secret "),
            ("PUSH_ATTACHMENT_SCAN_TIMEOUT_SECONDS", "30"),
            ("PUSH_ATTACHMENT_SCAN_RETRIES", "0"),
            ("PUSH_ATTACHMENT_SCAN_CONCURRENCY", "8"),
            ("PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS", "7"),
        ],
    ]
    .concat();
    let scan = config(&all).unwrap();
    assert_eq!(scan.url.as_deref(), Some("https://scanner.example/scan"));
    assert_eq!(scan.token.as_ref().map(ScanToken::expose), Some("secret"));
    assert_eq!(scan.timeout, Duration::from_secs(30));
    assert_eq!((scan.retries, scan.concurrency), (0, 8));
    assert_eq!(scan.quarantine_retention, Duration::from_secs(7 * 86_400));
}

#[test]
fn the_hook_needs_a_secure_url() {
    let mode = ("PUSH_ATTACHMENT_SCAN_MODE", "hook");
    assert_eq!(refused(&[mode]), URL);
    for url in ["not a url", "ftp://scanner/scan", "http://scanner/scan"] {
        assert_eq!(refused(&[mode, (URL, url)]), URL, "{url}");
    }
    let plain = [mode, (URL, "http://scanner/scan")];
    let allowed = [&plain[..], &[("PUSH_ATTACHMENT_SCAN_ALLOW_HTTP", "true")]].concat();
    assert!(config(&allowed).is_ok());
}

#[test]
fn the_url_and_the_token_are_never_shown() {
    let scan = config(&[&HOOK[..], &[("PUSH_ATTACHMENT_SCAN_TOKEN", "hunter2")]].concat());
    assert!(!format!("{scan:?}").contains("hunter2"));
    let error = config(&[
        ("PUSH_ATTACHMENT_SCAN_MODE", "hook"),
        (URL, "http://u:pw@h/"),
    ]);
    assert!(!format!("{error:?}").contains("pw@"));
}

#[test]
fn a_url_without_a_hook_is_ignored_and_other_values_are_checked() {
    assert_eq!(config(&[(URL, "junk")]).unwrap().url, None);
    for (name, value) in [
        ("PUSH_ATTACHMENT_SCAN_MODE", "clamav"),
        ("PUSH_ATTACHMENT_SCAN_TIMEOUT_SECONDS", "0"),
        ("PUSH_ATTACHMENT_SCAN_RETRIES", "11"),
        ("PUSH_ATTACHMENT_SCAN_CONCURRENCY", "33"),
        ("PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS", "366"),
        ("PUSH_ATTACHMENT_SCAN_IMAGES", "yes"),
    ] {
        assert_eq!(refused(&[(name, value)]), name);
    }
}
