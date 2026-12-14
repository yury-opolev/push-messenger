use super::*;

#[test]
fn selected_missing_names_override_interactive_entries_with_a_local_failure() {
    let link = Link {
        base_url: "http://127.0.0.1:1234/".into(),
        secret: "a".repeat(64),
        connections: vec![],
    };
    let servers = link.servers(&Selection::Names(vec!["missing".into()]));
    assert_eq!(
        servers["missing"]["url"],
        "http://127.0.0.1:1234/mcp/missing"
    );
    assert_eq!(
        servers["missing"]["headers"]["Authorization"],
        format!("Bearer {}", "a".repeat(64))
    );
}

#[test]
fn connections_are_opt_in_and_urls_cannot_leak_credentials_or_cross_https_boundaries() {
    assert!(!Selection::default().enabled());
    assert!(!serde_json::from_str::<Selection>("[]").unwrap().enabled());
    assert!(
        serde_json::from_str::<Selection>("\"all\"")
            .unwrap()
            .contains("notes")
    );
    assert!(serde_json::from_str::<Selection>("\"other\"").is_err());
    for value in [
        "http://example.test/mcp",
        "https://user:pass@example.test",
        "https://example.test/#secret",
        "file:///tokens",
    ] {
        assert!(secure_url(value).is_err(), "{value}");
    }
    for name in ["", "../notes", "notes/other", "push", "white space"] {
        assert!(!valid_name(name));
    }
    let link = Link {
        base_url: "http://evil.test:1234/".into(),
        secret: "a".repeat(64),
        connections: vec![],
    };
    assert!(link.validate().is_err());
    assert!(!format!("{link:?}").contains(&"a".repeat(64)));
}
