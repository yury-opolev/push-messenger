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
