use super::*;

const ALLOWED: [&str; 2] = ["/var/push-audit-exports", "blob://acct/exports/cases"];

fn allowed() -> Vec<String> {
    ALLOWED.iter().map(ToString::to_string).collect()
}

fn resolve_with(requested: &str, forbidden: &[&str]) -> Result<TargetUrl, TargetError> {
    resolve(requested, &allowed(), forbidden)
}

#[test]
fn an_allowed_target_and_its_children_resolve() {
    for requested in [
        "/var/push-audit-exports",
        "/var/push-audit-exports/",
        "/var/push-audit-exports/case-1",
        "/var/push-audit-exports/case-1/part",
    ] {
        let target = resolve_with(requested, &[]).unwrap();

        assert!(target.local_path().is_some(), "{requested}");
    }
}

#[test]
fn a_target_outside_the_allow_list_is_refused() {
    for requested in [
        "/var/other",
        "/var",
        "blob://acct/exports",
        "blob://other/exports/cases",
    ] {
        assert_eq!(
            resolve_with(requested, &[]).unwrap_err(),
            TargetError::NotAllowed,
            "{requested}"
        );
    }
}

#[test]
fn a_prefix_trick_is_not_a_child() {
    for requested in ["/var/push-audit-exports-evil", "blob://acct/exports/cases2"] {
        assert_eq!(
            resolve_with(requested, &[]).unwrap_err(),
            TargetError::NotAllowed,
            "{requested}"
        );
    }
}

#[test]
fn dot_segments_queries_fragments_and_credentials_are_malformed() {
    for requested in [
        "/var/push-audit-exports/../secret",
        "/var/push-audit-exports/./x",
        "/var/push-audit-exports//x",
        "blob://acct/exports/cases/..",
        "blob://acct/exports/cases?sas=1",
        "blob://acct/exports/cases#frag",
        "blob://user:pass@acct/exports/cases",
        "relative/path",
        "",
        "ftp://acct/exports",
        "/",
    ] {
        assert_eq!(
            resolve_with(requested, &[]).unwrap_err(),
            TargetError::Malformed,
            "{requested}"
        );
    }
}

#[test]
fn other_clouds_are_unsupported() {
    for requested in ["s3://bucket/exports", "gs://bucket/exports"] {
        assert_eq!(
            resolve_with(requested, &[]).unwrap_err(),
            TargetError::Unsupported,
            "{requested}"
        );
    }
}

#[test]
fn a_target_inside_the_archive_or_staging_is_refused() {
    let forbidden = [
        "file:///var/push-audit-exports/archive",
        "blob://acct/exports/cases/staging",
    ];

    for requested in [
        "/var/push-audit-exports/archive",
        "/var/push-audit-exports/archive/days",
        "blob://acct/exports/cases/staging/x",
    ] {
        assert_eq!(
            resolve_with(requested, &forbidden).unwrap_err(),
            TargetError::NotAllowed,
            "{requested}"
        );
    }
    assert!(resolve_with("/var/push-audit-exports/archive-copy", &forbidden).is_ok());
}

#[test]
fn a_blob_target_maps_to_the_azure_url() {
    let target = resolve_with("blob://acct/exports/cases/c1", &[]).unwrap();

    assert_eq!(
        target.open_url(),
        "https://acct.blob.core.windows.net/exports/cases/c1"
    );
    assert_eq!(target.shown(), "blob://acct/exports/cases/c1");
    assert!(target.local_path().is_none());
}

#[test]
fn the_azure_https_form_is_the_same_target() {
    let allowed = vec!["https://acct.blob.core.windows.net/exports/cases".to_string()];

    let target = resolve("blob://acct/exports/cases/c2", &allowed, &[]).unwrap();

    assert_eq!(target.shown(), "blob://acct/exports/cases/c2");
}

#[test]
fn a_local_target_names_its_directory_and_a_file_url() {
    let target = resolve_with("/var/push-audit-exports/case-1", &[]).unwrap();

    assert_eq!(target.shown(), "/var/push-audit-exports/case-1");
    assert!(target.open_url().starts_with("file://"));
    assert!(target.open_url().ends_with("/case-1/"));
}

#[test]
fn escaped_slashes_and_dots_are_malformed_in_any_case() {
    for requested in [
        "/var/push-audit-exports/%2F..%2Fsecret",
        "/var/push-audit-exports/%2f",
        "/var/push-audit-exports/%2E%2E/x",
        "/var/push-audit-exports/%2e%2e",
        "/var/push-audit-exports/a%5Cb",
        "blob://acct/exports/cases/%2e%2E/x",
        "blob://acct/exports/cases/a%2Fb",
        "file:///var/push-audit-exports/%2E%2E/x",
    ] {
        assert_eq!(
            resolve_with(requested, &[]).unwrap_err(),
            TargetError::Malformed,
            "{requested}"
        );
    }
}

#[test]
fn an_escaped_name_that_stays_in_one_segment_is_still_allowed() {
    let target = resolve_with("/var/push-audit-exports/case%201", &[]).unwrap();

    assert_eq!(target.shown(), "/var/push-audit-exports/case 1");
}

fn target_in(directory: &std::path::Path, child: &str) -> TargetUrl {
    let allowed = vec![directory.to_str().unwrap().to_string()];
    let requested = format!("{}/{child}", directory.to_str().unwrap());
    resolve(&requested, &allowed, &[]).unwrap()
}

#[test]
fn a_local_directory_under_the_allowed_root_is_confined_before_it_exists() {
    let root = tempfile::tempdir().unwrap();
    let allowed = vec![root.path().to_str().unwrap().to_string()];
    let target = target_in(root.path(), "case-1/part");

    assert!(confine(&target, &allowed, &[]).is_ok());
    assert!(!root.path().join("case-1").exists());
}

#[test]
fn a_local_directory_inside_the_archive_is_not_confined() {
    let root = tempfile::tempdir().unwrap();
    let allowed = vec![root.path().to_str().unwrap().to_string()];
    let archive = root.path().join("archive");
    std::fs::create_dir(&archive).unwrap();
    let forbidden = url::Url::from_directory_path(&archive).unwrap().to_string();
    let target = target_in(root.path(), "archive/export");

    let refused = confine(&target, &allowed, &[forbidden.as_str()]);

    assert_eq!(refused.unwrap_err(), TargetError::NotAllowed);
}

/// Makes `link` point at `original`. `false` when the system does not let this user.
fn link(original: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(original, link).is_ok();
    #[cfg(windows)]
    return std::os::windows::fs::symlink_dir(original, link).is_ok();
}

#[test]
fn a_symlink_out_of_the_allowed_root_or_into_the_archive_is_not_confined() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let allowed = vec![root.path().to_str().unwrap().to_string()];
    let archive = root.path().join("archive");
    std::fs::create_dir(&archive).unwrap();
    if !link(outside.path(), &root.path().join("escape"))
        || !link(&archive, &root.path().join("shortcut"))
    {
        return;
    }
    let forbidden = url::Url::from_directory_path(&archive).unwrap().to_string();

    let escaped = confine(&target_in(root.path(), "escape/x"), &allowed, &[]);
    let shortcut = confine(
        &target_in(root.path(), "shortcut/x"),
        &allowed,
        &[forbidden.as_str()],
    );

    assert_eq!(escaped.unwrap_err(), TargetError::NotAllowed);
    assert_eq!(shortcut.unwrap_err(), TargetError::NotAllowed);
}

#[test]
fn a_blob_target_needs_no_confinement() {
    let target = resolve_with("blob://acct/exports/cases/c1", &[]).unwrap();

    assert!(confine(&target, &allowed(), &[]).is_ok());
}
