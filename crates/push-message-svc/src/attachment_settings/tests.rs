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
