use super::*;

pub(crate) fn endpoint() -> push_bridge_control::Endpoint {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    #[cfg(windows)]
    {
        push_bridge_control::endpoint(&format!("mcp-test-{}-{n}", std::process::id())).unwrap()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Keep paths below sockaddr_un's bound even in a deeply nested CI checkout.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let runtime = root
            .join("target")
            .join(format!("mi{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        push_bridge_control::Endpoint::Socket(runtime.join("s").join(format!("{n}.sock")))
    }
}

#[test]
fn revised_schema_is_explicit_oauth_only() {
    let config: ConnectionConfig = serde_json::from_value(serde_json::json!({
        "name":"notes","url":"https://mcp.example.test/mcp","client_id":"public",
        "scopes":["offline_access"],"redirect_port":0
    }))
    .expect("revised OAuth configuration");
    config.validate().unwrap();
    for bad in [
        serde_json::json!({"name":"notes","url":"https://example.test","scopes":[]}),
        serde_json::json!({"name":"notes","mode":"helper","command":"helper","args":["{port}"]}),
    ] {
        assert!(serde_json::from_value::<ConnectionConfig>(bad).is_err());
    }

    for name in ["x", "Upper", "with_underscore", "1notes", "../notes"] {
        assert!(!valid_name(name), "{name}");
    }
    assert!(valid_name("notes-2"));
}

#[test]
fn resource_indicator_validation() {
    let base = serde_json::json!({
        "name":"notes","url":"https://example.test/mcp","client_id":"public","scopes":[]
    });
    for resource in [
        serde_json::json!("api://example-app"),
        serde_json::json!("urn:example:resource"),
        serde_json::json!(false),
        serde_json::Value::Null,
    ] {
        let mut value = base.clone();
        value["resource"] = resource;
        serde_json::from_value::<ConnectionConfig>(value)
            .unwrap()
            .validate()
            .unwrap();
    }
    for resource in [
        serde_json::json!(true),
        serde_json::json!(42),
        serde_json::json!(""),
        serde_json::json!("relative/path"),
        serde_json::json!("https://example.test/#fragment"),
        serde_json::json!("api://bad\nvalue"),
        serde_json::json!("urn:%GG"),
        serde_json::json!(format!("urn:{}", "x".repeat(4096))),
    ] {
        let mut value = base.clone();
        value["resource"] = resource.clone();
        assert!(
            serde_json::from_value::<ConnectionConfig>(value)
                .map(|c| c.validate().is_err())
                .unwrap_or(true),
            "{resource}"
        );
    }
}

#[test]
fn configurable_redirect_validation_and_defaults() {
    let base = serde_json::json!({
        "name":"notes","url":"https://example.test/mcp","client_id":"public","scopes":[]
    });
    let config: ConnectionConfig = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(
        config.loopback_redirect().unwrap(),
        ("127.0.0.1", "/callback", 0)
    );
    for redirect in [
        serde_json::json!({"scheme":"com.example.app://auth"}),
        serde_json::json!({"scheme":"msal1234://auth/callback"}),
        serde_json::json!({"scheme":"com.example.app:/callback"}),
        serde_json::json!({"loopback":{"host":"localhost","path":"","port":0}}),
        serde_json::json!({"loopback":{"host":"::1","path":"/callback","port":8080}}),
    ] {
        let mut value = base.clone();
        value["redirect"] = redirect;
        serde_json::from_value::<ConnectionConfig>(value)
            .unwrap()
            .validate()
            .unwrap();
    }
    for redirect in [
        serde_json::json!({"scheme":"https://auth"}),
        serde_json::json!({"scheme":"file:///auth"}),
        serde_json::json!({"scheme":"javascript:alert(1)"}),
        serde_json::json!({"scheme":"mailto:auth"}),
        serde_json::json!({"scheme":"ms-settings://auth"}),
        serde_json::json!({"scheme":"c:/callback"}),
        serde_json::json!({"scheme":"c://auth/callback"}),
        serde_json::json!({"scheme":"com.example.app://auth/%GG"}),
        serde_json::json!({"scheme":"com.example.app://auth?x=1"}),
        serde_json::json!({"scheme":"com.example.app://auth#fragment"}),
        serde_json::json!({"scheme":"com.example.app://user:pass@auth"}),
        serde_json::json!({"scheme":"com.example.app://auth:42"}),
        serde_json::json!({"loopback":{"host":"example.test","path":"","port":0}}),
        serde_json::json!({"loopback":{"host":"localhost","path":"callback","port":0}}),
        serde_json::json!({"loopback":{"host":"localhost","path":"/callback?x","port":0}}),
        serde_json::json!({"loopback":{"host":"localhost","path":"//auth","port":0}}),
        serde_json::json!({"loopback":{"host":"localhost","path":"/a/../b","port":0}}),
        serde_json::json!({"loopback":{"host":"localhost","path":"/%GG","port":0}}),
        serde_json::json!({"loopback":{"host":"localhost","path":"","port":65536}}),
        serde_json::json!({"scheme":"com.example.app://auth","loopback":{"host":"localhost","path":"","port":0}}),
    ] {
        let mut value = base.clone();
        value["redirect"] = redirect.clone();
        assert!(
            serde_json::from_value::<ConnectionConfig>(value)
                .map(|c| c.validate().is_err())
                .unwrap_or(true),
            "{redirect}"
        );
    }
}

#[test]
fn scheme_ownership_is_unique_across_connections() {
    let make = |name| {
        serde_json::from_value::<ConnectionConfig>(serde_json::json!({
            "name":name,"url":"https://example.test/mcp","client_id":"public","scopes":[],
            "redirect":{"scheme":"com.example.app://auth"}
        }))
        .unwrap()
    };
    assert!(validate_configs(&[make("notes"), make("other")]).is_err());
}
