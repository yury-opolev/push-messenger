//! Answers as AWS S3 and MinIO send them.

use super::*;

const LOCKED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ObjectLockConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <ObjectLockEnabled>Enabled</ObjectLockEnabled>
  <Rule><DefaultRetention><Mode>COMPLIANCE</Mode><Days>365</Days></DefaultRetention></Rule>
</ObjectLockConfiguration>"#;

const VERSIONS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListVersionsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>trail</Name><Prefix>archive/days/</Prefix><KeyMarker></KeyMarker>
  <VersionIdMarker></VersionIdMarker><NextKeyMarker>archive/days/b</NextKeyMarker>
  <NextVersionIdMarker>v3</NextVersionIdMarker><MaxKeys>1000</MaxKeys>
  <IsTruncated>true</IsTruncated>
  <Version><Key>archive/days/a</Key><VersionId>v1</VersionId><IsLatest>true</IsLatest>
    <LastModified>2026-12-21T05:00:00.000Z</LastModified><ETag>"x"</ETag><Size>4</Size>
    <StorageClass>STANDARD</StorageClass></Version>
  <DeleteMarker><Key>archive/days/b</Key><VersionId>v3</VersionId><IsLatest>true</IsLatest>
    <LastModified>2026-12-21T05:01:00.000Z</LastModified></DeleteMarker>
  <Version><Key>archive/days/b</Key><VersionId>v2</VersionId><IsLatest>false</IsLatest>
    <LastModified>2026-12-21T05:00:00.000Z</LastModified><ETag>"y"</ETag><Size>4</Size>
    <StorageClass>STANDARD</StorageClass></Version>
</ListVersionsResult>"#;

#[test]
fn the_lock_settings_are_read_with_their_default_retention() {
    let read = lock_configuration(LOCKED).unwrap();
    assert_eq!(
        read,
        LockConfiguration {
            enabled: true,
            mode: Some("COMPLIANCE".into()),
            days: Some(365),
            years: None,
        }
    );

    let bare = "<ObjectLockConfiguration><ObjectLockEnabled>Enabled</ObjectLockEnabled>\
                </ObjectLockConfiguration>";
    assert_eq!(
        lock_configuration(bare).unwrap(),
        LockConfiguration {
            enabled: true,
            ..LockConfiguration::default()
        }
    );
    let years = "<ObjectLockConfiguration><Rule><DefaultRetention><Mode>GOVERNANCE</Mode>\
                 <Years>2</Years></DefaultRetention></Rule></ObjectLockConfiguration>";
    let governance = lock_configuration(years).unwrap();
    assert!(!governance.enabled);
    assert_eq!(
        (governance.mode.as_deref(), governance.years),
        (Some("GOVERNANCE"), Some(2))
    );
}

#[test]
fn the_retention_of_a_version_is_read_with_its_date() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Retention xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Mode>COMPLIANCE</Mode>
<RetainUntilDate>2027-12-21T05:00:00.123Z</RetainUntilDate></Retention>"#;

    let read = retention(xml).unwrap();

    assert_eq!(read.mode, "COMPLIANCE");
    assert_eq!(
        read.retain_until,
        "2027-12-21T05:00:00.123Z".parse::<DateTime<Utc>>().unwrap()
    );
}

#[test]
fn a_page_of_versions_keeps_delete_markers_and_the_next_markers() {
    let page = versions_page(VERSIONS).unwrap();

    let found: Vec<(&str, &str, bool)> = page
        .versions
        .iter()
        .map(|version| {
            (
                version.name.as_str(),
                version.version.as_str(),
                version.delete_marker,
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("archive/days/a", "v1", false),
            ("archive/days/b", "v2", false),
            ("archive/days/b", "v3", true),
        ]
    );
    assert_eq!(page.next, Some(("archive/days/b".into(), "v3".into())));
    let last = "<ListVersionsResult><IsTruncated>false</IsTruncated></ListVersionsResult>";
    assert_eq!(
        versions_page(last).unwrap(),
        VersionsPage {
            versions: Vec::new(),
            next: None,
        }
    );
    let key_only = "<ListVersionsResult><IsTruncated>true</IsTruncated>\
                    <NextKeyMarker>k</NextKeyMarker></ListVersionsResult>";
    assert_eq!(
        versions_page(key_only).unwrap().next,
        Some(("k".into(), String::new()))
    );
}

#[test]
fn an_unreadable_answer_or_a_truncated_page_without_markers_is_refused() {
    let truncated = "<ListVersionsResult><IsTruncated>true</IsTruncated></ListVersionsResult>";
    let silent = "<ListVersionsResult><Version><Key>k</Key><VersionId>v</VersionId></Version>\
                  </ListVersionsResult>";
    let unnamed = "<ListVersionsResult><IsTruncated>false</IsTruncated>\
                   <DeleteMarker><Key>k</Key><VersionId></VersionId></DeleteMarker>\
                   </ListVersionsResult>";
    let other_root = "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>";
    let wrapped = "<Error><Mode>COMPLIANCE</Mode>\
                   <RetainUntilDate>2027-12-21T05:00:00Z</RetainUntilDate></Error>";
    for refused in [
        versions_page(truncated).unwrap_err(),
        versions_page(silent).unwrap_err(),
        versions_page(unnamed).unwrap_err(),
        versions_page(other_root).unwrap_err(),
        retention(wrapped).unwrap_err(),
        lock_configuration("").unwrap_err(),
        versions_page("not xml").unwrap_err(),
        retention("<Retention><Mode>COMPLIANCE</Mode></Retention>").unwrap_err(),
        lock_configuration("<<").unwrap_err(),
    ] {
        assert!(matches!(refused, SinkError::Request(_)), "{refused}");
    }
}

#[test]
fn the_code_of_an_error_is_read() {
    let denied = "<Error><Code>AccessDenied</Code><Message>Access Denied</Message>\
                  <RequestId>1</RequestId></Error>";

    assert_eq!(error_code(denied).as_deref(), Some("AccessDenied"));
    assert_eq!(error_code(""), None);
    assert_eq!(error_code("<Other><Code>AccessDenied</Code></Other>"), None);
    let worm = "<Error><Code>InvalidRequest</Code>\
                <Message>Object is WORM protected and cannot be overwritten</Message></Error>";
    assert!(says_locked(worm));
    assert!(!says_locked(denied));
    assert!(!says_locked("<Error><Code>InvalidRequest</Code></Error>"));
}
