//! File type detection, reconciliation and name cleaning on arbitrary input: they never panic,
//! a cleaned name is safe and stable, and detection reads only the head.

#![no_main]

use libfuzzer_sys::fuzz_target;
use push_media::files::{MAX_FILE_NAME_BYTES, MAX_HEAD_BYTES, detect, download_file_name, reconcile, sanitize_file_name};

fuzz_target!(|data: &[u8]| {
    let detected = detect(data);
    assert_eq!(detected, detect(&data[..data.len().min(MAX_HEAD_BYTES)]));
    let text = String::from_utf8_lossy(data);
    let (media_type, extension) = reconcile(detected, Some(&text), Some(&text));
    assert!(!media_type.is_empty());
    assert!(extension.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let name = sanitize_file_name(&text);
    assert!(!name.is_empty() && name.len() <= MAX_FILE_NAME_BYTES);
    assert!(!name.chars().any(|c| c.is_control() || "/\\".contains(c)));
    assert_eq!(sanitize_file_name(&name), name);
    let download = download_file_name(&text, &extension);
    assert!(download.len() <= MAX_FILE_NAME_BYTES);
    assert_eq!(sanitize_file_name(&download), download);
});
