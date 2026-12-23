use super::{Decision, DenyReason, Detected, FilePolicy, OCTET_STREAM, PolicyError, PolicyMode};

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn always_deny() -> Vec<String> {
    strings(&["executables", "scripts", "installers"])
}

fn allowlist(allow: &[&str]) -> FilePolicy {
    FilePolicy::parse(PolicyMode::Allowlist, &strings(allow), &[], &always_deny()).unwrap()
}

fn decide(policy: &FilePolicy, media_type: &str) -> Decision {
    policy.decide(&Detected::of(media_type))
}

const DEFAULT_ALLOW: [&str; 15] = [
    "pdf",
    "text",
    "markdown",
    "csv",
    "json",
    "xml",
    "log",
    "office",
    "opendocument",
    "zip",
    "gzip",
    "tar",
    "7z",
    "audio",
    "video",
];

#[test]
fn the_default_allowlist_accepts_documents_archives_and_media_only() {
    let policy = allowlist(&DEFAULT_ALLOW);
    for media_type in [
        "application/pdf",
        "text/plain",
        "text/markdown",
        "text/csv",
        "text/x-log",
        "application/json",
        "application/xml",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/vnd.oasis.opendocument.text",
        "application/zip",
        "application/gzip",
        "application/x-tar",
        "application/x-7z-compressed",
        "audio/mpeg",
        "video/mp4",
    ] {
        assert_eq!(decide(&policy, media_type), Decision::Allow, "{media_type}");
    }
    for media_type in [
        "image/svg+xml",
        "text/html",
        "application/vnd.rar",
        "image/png",
    ] {
        assert_eq!(
            decide(&policy, media_type),
            Decision::Deny(DenyReason::NotAllowed),
            "{media_type}"
        );
    }
}

#[test]
fn always_deny_beats_the_allowlist_and_the_denylist_and_any() {
    let exe = "application/vnd.microsoft.portable-executable";
    for mode in [PolicyMode::Allowlist, PolicyMode::Denylist, PolicyMode::Any] {
        let policy =
            FilePolicy::parse(mode, &strings(&["executables", "zip"]), &[], &always_deny())
                .unwrap();
        for media_type in [
            exe,
            "application/java-archive",
            "text/x-shellscript",
            "application/x-ole-storage",
            "application/vnd.android.package-archive",
        ] {
            assert_eq!(
                decide(&policy, media_type),
                Decision::Deny(DenyReason::AlwaysDenied),
                "{mode:?} {media_type}"
            );
        }
    }
}

#[test]
fn only_an_exact_listed_type_with_the_override_lifts_always_deny() {
    let exe = "application/vnd.microsoft.portable-executable";
    let by_group = FilePolicy::parse(
        PolicyMode::Allowlist,
        &strings(&["executables"]),
        &[],
        &always_deny(),
    )
    .unwrap()
    .with_override_always_deny(true);
    assert_eq!(
        decide(&by_group, exe),
        Decision::Deny(DenyReason::AlwaysDenied)
    );
    let without_flag =
        FilePolicy::parse(PolicyMode::Allowlist, &strings(&[exe]), &[], &always_deny()).unwrap();
    assert_eq!(
        decide(&without_flag, exe),
        Decision::Deny(DenyReason::AlwaysDenied)
    );
    let both = without_flag.with_override_always_deny(true);
    assert_eq!(decide(&both, exe), Decision::Allow);
    assert_eq!(
        decide(&both, "application/java-archive"),
        Decision::Deny(DenyReason::AlwaysDenied)
    );
}

#[test]
fn a_denylist_refuses_its_entries_and_an_empty_always_deny_refuses_nothing() {
    let policy = FilePolicy::parse(
        PolicyMode::Denylist,
        &[],
        &strings(&["video", "application/rtf"]),
        &always_deny(),
    )
    .unwrap();
    assert_eq!(
        decide(&policy, "video/mp4"),
        Decision::Deny(DenyReason::Denied)
    );
    assert_eq!(
        decide(&policy, "application/rtf"),
        Decision::Deny(DenyReason::Denied)
    );
    assert_eq!(decide(&policy, "application/pdf"), Decision::Allow);
    assert_eq!(decide(&policy, "text/html"), Decision::Allow);
    let open = FilePolicy::parse(PolicyMode::Denylist, &[], &[], &[]).unwrap();
    assert_eq!(decide(&open, "application/x-elf"), Decision::Allow);
}

#[test]
fn unknown_content_is_allowed_only_under_any() {
    let unknown = Detected::of(OCTET_STREAM);
    let any = FilePolicy::parse(PolicyMode::Any, &[], &[], &always_deny()).unwrap();
    assert_eq!(any.decide(&unknown), Decision::Allow);
    let listed = strings(&["application/octet-stream", "pdf"]);
    for mode in [PolicyMode::Allowlist, PolicyMode::Denylist] {
        let policy = FilePolicy::parse(mode, &listed, &[], &always_deny()).unwrap();
        assert_eq!(
            policy.decide(&unknown),
            Decision::Deny(DenyReason::UnknownType),
            "{mode:?}"
        );
    }
    assert_eq!(Detected::of("application/x-something-else"), unknown);
}

#[test]
fn entries_are_trimmed_case_folded_and_validated() {
    let policy = allowlist(&[" PDF ", "Text/Plain"]);
    assert_eq!(decide(&policy, "application/pdf"), Decision::Allow);
    assert_eq!(decide(&policy, "text/plain"), Decision::Allow);
    let exact = allowlist(&["application/x-custom"]);
    let custom = Detected {
        media_type: "application/x-custom",
        family: super::FileFamily::Unknown,
    };
    assert_eq!(
        exact.decide(&custom),
        Decision::Allow,
        "an exact type outside the table"
    );
    for bad in [
        "", "pdfs", "no slash", "a/", "/b", "a/b/c", "a/b;c", "doc\u{0}", "é/x",
    ] {
        let error = FilePolicy::parse(PolicyMode::Any, &strings(&[bad]), &[], &[]).unwrap_err();
        assert_eq!(
            error,
            PolicyError::UnknownEntry(bad.trim().to_ascii_lowercase()),
            "{bad:?}"
        );
    }
    assert!(FilePolicy::parse(PolicyMode::Any, &[], &strings(&["nope"]), &[]).is_err());
    assert!(FilePolicy::parse(PolicyMode::Any, &[], &[], &strings(&["nope"])).is_err());
}

#[test]
fn the_error_and_mode_read_well() {
    assert_eq!(
        PolicyError::UnknownEntry("x".into()).to_string(),
        "unknown file type or group: x"
    );
    assert_eq!("allowlist".parse(), Ok(PolicyMode::Allowlist));
    assert_eq!("Denylist".parse(), Ok(PolicyMode::Denylist));
    assert_eq!("ANY".parse(), Ok(PolicyMode::Any));
    assert!("all".parse::<PolicyMode>().is_err());
    assert!(DenyReason::AlwaysDenied.to_string().contains("always"));
    for reason in [
        DenyReason::NotAllowed,
        DenyReason::Denied,
        DenyReason::UnknownType,
    ] {
        assert!(!reason.to_string().is_empty());
    }
}

#[test]
fn every_detectable_type_is_in_the_table() {
    for entry in super::groups::TYPES {
        assert_eq!(Detected::of(entry.media_type).media_type, entry.media_type);
    }
}

#[test]
fn the_group_names_are_the_ones_a_policy_accepts() {
    let names = super::group_names();
    assert!(names.len() > 10 && names.windows(2).all(|pair| pair[0] < pair[1]));
    for name in names {
        assert!(FilePolicy::parse(PolicyMode::Any, &strings(&[name]), &[], &[]).is_ok());
    }
}
