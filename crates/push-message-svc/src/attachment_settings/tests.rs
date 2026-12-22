use push_credentials::SecretReloader;

use super::*;
use crate::files_config::FilesConfig;

fn enabled() -> AttachmentsConfig {
    AttachmentsConfig {
        enabled: true,
        link_key: Some("a".repeat(44)),
        max_bytes: 123,
        max_pixels: 456,
        uploads_per_hour: 7,
        bytes_per_day: 890,
        link_ttl: std::time::Duration::from_secs(60),
        max_concurrent_decodes: 3,
        max_concurrent_uploads: 4,
        files: FilesConfig {
            enabled: true,
            max_bytes: 99,
            ..FilesConfig::default()
        },
        ..AttachmentsConfig::default()
    }
}

#[test]
fn attachments_off_or_without_a_key_serve_nothing() {
    let reloader = SecretReloader::new(None);
    let off = AttachmentsConfig {
        enabled: false,
        ..enabled()
    };
    let keyless = AttachmentsConfig {
        link_key: None,
        ..enabled()
    };
    assert!(attachment_settings(&reloader, &off).unwrap().is_none());
    assert!(attachment_settings(&reloader, &keyless).unwrap().is_none());
}

#[test]
fn the_settings_carry_every_configured_limit_and_the_file_settings() {
    let reloader = SecretReloader::new(None);
    let config = enabled();
    let settings = attachment_settings(&reloader, &config).unwrap().unwrap();
    assert_eq!(
        (
            settings.max_bytes,
            settings.max_pixels,
            settings.quota.uploads_per_hour,
            settings.quota.bytes_per_day,
        ),
        (123, 456, 7, 890)
    );
    assert_eq!(settings.link_ttl, TimeDelta::seconds(60));
    assert_eq!(
        (
            settings.max_concurrent_decodes,
            settings.max_concurrent_uploads
        ),
        (3, 4)
    );
    assert_eq!(settings.files, config.files);
}

#[test]
fn a_link_is_signed_by_the_key_and_ends_when_the_ttl_does() {
    let keys = LinkKeys::build(&"a".repeat(44), None).unwrap();
    let settings = AttachmentSettings::new(ReloadableSecret::fixed(keys));
    let (attachment, user) = (AttachmentId::new(), UserId::new());
    let now = Utc::now();
    let link = settings.link(attachment, user, now);
    assert_eq!(link.expires_at, micros(now + TimeDelta::seconds(300)));
    assert!(link.url.contains(&attachment.0.to_string()));
    let owner = settings.owner_link(attachment, user, UserId::new(), now);
    assert!(owner.url.contains("sig=owner."));
}

fn with_blocklist(path: &std::path::Path) -> AttachmentsConfig {
    let mut config = enabled();
    config.files.hash_blocklist = Some(path.to_owned());
    config
}

#[test]
fn the_blocklist_the_admin_named_is_read_at_start_and_a_missing_one_stops_the_start() {
    let reloader = SecretReloader::new(None);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    std::fs::write(&path, "ab".repeat(32)).unwrap();
    let settings = attachment_settings(&reloader, &with_blocklist(&path))
        .unwrap()
        .unwrap();
    assert!(settings.blocklist.contains(&[0xab; 32]));

    let missing = directory.path().join("absent");
    assert!(attachment_settings(&reloader, &with_blocklist(&missing)).is_err());
    let plain = attachment_settings(&reloader, &enabled()).unwrap().unwrap();
    assert!(!plain.blocklist.contains(&[0xab; 32]));
}

#[test]
fn a_message_carries_files_only_while_files_are_on() {
    let reloader = SecretReloader::new(None);
    let mut config = enabled();
    config.files.max_per_message = 7;
    let on = attachment_settings(&reloader, &config).unwrap().unwrap();
    assert_eq!(on.max_files_per_message(), 7);
    config.files.enabled = false;
    let off = attachment_settings(&reloader, &config).unwrap().unwrap();
    assert_eq!(off.max_files_per_message(), 0);
}
#[tokio::test]
async fn the_service_reads_the_blocklist_again_at_the_configured_interval() {
    let reloader = SecretReloader::new(None);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    std::fs::write(&path, "").unwrap();
    let mut config = with_blocklist(&path);
    config.files.blocklist_reload = std::time::Duration::from_millis(20);
    let settings = attachment_settings(&reloader, &config).unwrap().unwrap();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let task = settings.watch_blocklist(&shutdown).unwrap();

    std::fs::write(&path, "cd".repeat(32)).unwrap();
    for _ in 0..500 {
        if settings.blocklist.contains(&[0xcd; 32]) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(settings.blocklist.contains(&[0xcd; 32]));
    shutdown.cancel();
    task.await.unwrap();
    assert!(
        attachment_settings(&reloader, &enabled())
            .unwrap()
            .unwrap()
            .watch_blocklist(&shutdown)
            .is_none()
    );
}
