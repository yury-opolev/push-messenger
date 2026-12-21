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
