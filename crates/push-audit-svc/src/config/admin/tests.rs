use std::collections::BTreeMap;

use super::*;

const TOKEN: &str = "an-operator-token-of-at-least-32-characters";

fn read(pairs: &[(&str, &str)]) -> Result<Option<AdminConfig>, StartupError> {
    let values: BTreeMap<String, String> = pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    AdminConfig::from_lookup(&|name| values.get(name).cloned())
}

fn entra() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "PUSH_AUDIT_ADMIN_ENTRA_ALLOWED_TENANTS",
            "33333333-0000-4000-8000-000000000003",
        ),
        (
            "PUSH_AUDIT_ADMIN_ENTRA_CLIENT_ID",
            "11111111-0000-4000-8000-000000000001",
        ),
    ]
}

#[test]
fn with_no_token_and_no_entra_the_listener_is_off() {
    assert!(read(&[]).unwrap().is_none());
    assert!(
        read(&[("PUSH_AUDIT_ADMIN_ADDR", "127.0.0.1:9000")])
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_token_turns_the_listener_on_at_its_default_address() {
    let config = read(&[(TOKEN_VARIABLE, TOKEN)]).unwrap().unwrap();

    assert_eq!(config.addr, "0.0.0.0:8090".parse().unwrap());
    assert!(config.tokens.unwrap().admits(TOKEN));
    assert!(config.entra.is_none());
    assert!(!config.token_disabled);
}

#[test]
fn a_secondary_token_is_admitted_too_and_needs_a_primary() {
    let both = [
        (TOKEN_VARIABLE, TOKEN),
        (
            SECONDARY_VARIABLE,
            "another-operator-token-of-32-characters",
        ),
    ];
    let tokens = read(&both).unwrap().unwrap().tokens.unwrap();
    assert!(tokens.admits("another-operator-token-of-32-characters"));

    let alone = read(&[(SECONDARY_VARIABLE, TOKEN)]);
    assert!(matches!(
        alone,
        Err(StartupError::Invalid {
            name: SECONDARY_VARIABLE,
            ..
        })
    ));
}

#[test]
fn a_token_comes_from_a_file_and_not_from_both() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), format!("{TOKEN}\n")).unwrap();
    let path = file.path().to_str().unwrap();

    let config = read(&[("PUSH_AUDIT_ADMIN_TOKEN_FILE", path)])
        .unwrap()
        .unwrap();
    let both = read(&[
        (TOKEN_VARIABLE, TOKEN),
        ("PUSH_AUDIT_ADMIN_TOKEN_FILE", path),
    ]);

    assert!(config.tokens.unwrap().admits(TOKEN));
    assert!(matches!(both, Err(StartupError::Invalid { .. })));
}

#[test]
fn a_token_that_is_short_long_or_not_visible_ascii_is_refused() {
    for bad in [
        "short".to_string(),
        "x".repeat(257),
        format!("{TOKEN} with a space"),
        format!("{TOKEN}é"),
    ] {
        let refused = read(&[(TOKEN_VARIABLE, &bad)]);

        assert!(
            matches!(
                refused,
                Err(StartupError::Invalid {
                    name: TOKEN_VARIABLE,
                    ..
                })
            ),
            "{bad:?}"
        );
        assert!(!format!("{refused:?}").contains(&bad));
    }
}

#[test]
fn entra_turns_the_listener_on_with_the_audit_admin_role_by_default() {
    let config = read(&entra()).unwrap().unwrap();

    let settings = config.entra.unwrap();
    assert_eq!(settings.required_role.as_deref(), Some("Audit.Admin"));
    assert!(config.tokens.is_none());
}

#[test]
fn the_required_role_can_be_changed_and_cannot_be_empty() {
    let mut named = entra();
    named.push(("PUSH_AUDIT_ADMIN_ENTRA_REQUIRED_ROLE", "Trail.Reader"));
    let mut empty = entra();
    empty.push(("PUSH_AUDIT_ADMIN_ENTRA_REQUIRED_ROLE", "  "));

    let config = read(&named).unwrap().unwrap();
    let refused = read(&empty);

    assert_eq!(
        config.entra.unwrap().required_role.as_deref(),
        Some("Trail.Reader")
    );
    assert!(matches!(refused, Err(StartupError::Invalid { .. })));
}

#[test]
fn half_an_entra_setup_is_refused() {
    let refused = read(&[(
        "PUSH_AUDIT_ADMIN_ENTRA_CLIENT_ID",
        "11111111-0000-4000-8000-000000000001",
    )]);

    assert!(matches!(refused, Err(StartupError::Invalid { .. })));
}

#[test]
fn disabling_the_token_makes_entra_mandatory() {
    let mut with_entra = entra();
    with_entra.push((TOKEN_VARIABLE, TOKEN));
    with_entra.push((DISABLED_VARIABLE, "true"));

    let config = read(&with_entra).unwrap().unwrap();
    let without = read(&[(TOKEN_VARIABLE, TOKEN), (DISABLED_VARIABLE, "true")]);
    let word = read(&[(TOKEN_VARIABLE, TOKEN), (DISABLED_VARIABLE, "yes")]);

    assert!(config.token_disabled && config.entra.is_some());
    assert!(matches!(
        without,
        Err(StartupError::Invalid {
            name: DISABLED_VARIABLE,
            ..
        })
    ));
    assert!(matches!(
        word,
        Err(StartupError::Invalid {
            name: DISABLED_VARIABLE,
            ..
        })
    ));
}

#[test]
fn the_address_must_be_a_socket_address() {
    let moved = read(&[
        (TOKEN_VARIABLE, TOKEN),
        ("PUSH_AUDIT_ADMIN_ADDR", "127.0.0.1:9000"),
    ]);
    let bad = read(&[
        (TOKEN_VARIABLE, TOKEN),
        ("PUSH_AUDIT_ADMIN_ADDR", "everywhere"),
    ]);

    assert_eq!(
        moved.unwrap().unwrap().addr,
        "127.0.0.1:9000".parse().unwrap()
    );
    assert!(matches!(
        bad,
        Err(StartupError::Invalid {
            name: ADDR_VARIABLE,
            ..
        })
    ));
}

#[test]
fn the_debug_form_shows_neither_tokens_nor_tenants() {
    let mut all = entra();
    all.push((TOKEN_VARIABLE, TOKEN));

    let shown = format!("{:?}", read(&all).unwrap().unwrap());

    assert!(!shown.contains(TOKEN));
    assert!(!shown.contains("33333333"));
}
