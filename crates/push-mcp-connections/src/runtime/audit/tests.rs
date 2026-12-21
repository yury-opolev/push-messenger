//! The redaction before an MCP request leaves the tray's process: the secrets table.

use serde_json::json;

use super::*;

fn seen_with(arguments: Value) -> McpSeen {
    McpSeen {
        instance: Some("0011223344556677".into()),
        connection: "notes".into(),
        destination: redact_destination("https://api.example.com:8443/mcp?code=x").unwrap(),
        method: "tools/call".into(),
        tool: Some("search".into()),
        arguments: redacted_arguments(&json!({
            "method": "tools/call",
            "params": { "arguments": arguments }
        })),
        status: McpOutcome::Ok,
        error_code: None,
        result_size: None,
        started_ms: 0,
        duration_ms: 1,
    }
}

/// Each text holds a secret that must never reach the bridge.
const SECRETS: [(&str, &str); 12] = [
    (
        "Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345",
        "abcdefghijklmnop",
    ),
    ("Basic dXNlcjpwYXNzd29yZDEyMzQ1Njc4", "dXNlcjpwYXNz"),
    (
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJl",
        "eyJhbGci",
    ),
    ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", "ghp_abcdefghij"),
    ("xoxb-1234567890-abcdefghijkl", "xoxb-1234567890"),
    ("AKIAABCDEFGHIJKLMNOP", "AKIAABCDEFGH"),
    (
        "-----BEGIN PRIVATE KEY-----MIIEvQIBADANBg-----END PRIVATE KEY-----",
        "MIIEvQIBADANBg",
    ),
    ("password=hunter2hunter2", "hunter2hunter2"),
    ("client_secret=sup3rs3cretvalue", "sup3rs3cretvalue"),
    ("https://h.example/p?code=x1y2z3secret", "x1y2z3secret"),
    ("https://user:pw0rdvalue@h.example/path", "pw0rdvalue"),
    (
        "http://[::1]:8080/cb?access_token=ipv6secret99",
        "ipv6secret99",
    ),
];

#[test]
fn no_secret_of_the_table_appears_in_what_is_seen() {
    for (text, secret) in SECRETS {
        let seen = seen_with(json!({ "note": text, "list": [text], "nested": { "deep": text } }));

        let wire = serde_json::to_string(&seen).unwrap();

        assert!(!wire.contains(secret), "{text}: {wire}");
        assert!(wire.contains("[redacted]"), "{text}: {wire}");
        assert!(
            wire.contains("api.example.com:8443"),
            "the host stays: {wire}"
        );
    }
}

#[test]
fn two_urls_in_one_string_are_both_covered() {
    let text = "see https://ok.example/docs and https://b.example/p?token=zz9secret99";

    let wire = serde_json::to_string(&seen_with(json!({ "note": text }))).unwrap();

    assert!(
        !wire.contains("zz9secret99") && !wire.contains("ok.example"),
        "{wire}"
    );
}

#[test]
fn a_value_under_a_secret_name_is_redacted_whatever_it_looks_like() {
    let seen = seen_with(json!({ "password": "short", "Authorization": "x", "query": "weekly" }));

    assert_eq!(
        seen.arguments,
        Some(json!({ "password": "[redacted]", "Authorization": "[redacted]", "query": "weekly" }))
    );
}

#[test]
fn floats_are_written_as_text() {
    let seen = seen_with(json!({ "ratio": 0.25, "count": 2 }));

    assert_eq!(seen.arguments, Some(json!({ "ratio": "0.25", "count": 2 })));
}

#[test]
fn only_a_tool_call_has_arguments() {
    let list = json!({ "method": "tools/list", "params": { "arguments": { "a": 1 } } });

    assert_eq!(redacted_arguments(&list), None);
}

#[test]
fn the_destination_is_the_host_and_port_only() {
    let cases = [
        ("https://api.example.com/mcp", Some("api.example.com")),
        (
            "https://api.example.com:8443/mcp?code=x#frag",
            Some("api.example.com:8443"),
        ),
        ("https://user:pass@h.example/p", Some("h.example")),
        ("http://[::1]:8080/cb?code=abc", Some("[::1]:8080")),
        ("not a url", None),
    ];

    for (url, host) in cases {
        assert_eq!(redact_destination(url).as_deref(), host, "{url}");
    }
}

#[test]
fn an_error_text_maps_to_how_the_request_ended() {
    let ended = |result: Result<Observed, String>| outcome_of(&result);

    assert_eq!(ended(Ok(Observed::default())), McpOutcome::Ok);
    let failed = Observed {
        error_code: Some(-32602),
        ..Observed::default()
    };
    assert_eq!(ended(Ok(failed)), McpOutcome::Error);
    assert_eq!(ended(Err("signed out".into())), McpOutcome::Cancelled);
    for timeout in [
        "MCP request timed out",
        "MCP stream expired",
        "MCP stream idle",
    ] {
        assert_eq!(
            ended(Err(timeout.into())),
            McpOutcome::TimedOut,
            "{timeout}"
        );
    }
    assert_eq!(
        ended(Err("MCP server refused request".into())),
        McpOutcome::Error
    );
}

#[test]
fn an_odd_tool_name_is_left_out() {
    assert_eq!(plain_name("search"), Some("search".to_owned()));
    assert_eq!(plain_name("search; drop"), None);
    assert_eq!(plain_name(""), None);
}

#[tokio::test]
async fn the_tap_passes_every_message_on_and_finds_the_error_code() {
    let (outer, mut received) = mpsc::channel(8);
    let (tap, task) = tap(outer, Some(json!(7)));

    tap.send(json!({ "method": "notifications/progress" }))
        .await
        .unwrap();
    tap.send(json!({ "id": 7, "error": { "code": -32001, "message": "no" } }))
        .await
        .unwrap();
    drop(tap);

    assert_eq!(task.await.unwrap(), Some(-32001));
    assert_eq!(
        received.recv().await.unwrap()["method"],
        "notifications/progress"
    );
    assert_eq!(received.recv().await.unwrap()["id"], 7);
}

#[test]
fn arguments_over_the_bridges_limit_leave_the_call_without_them() {
    let big = json!({ "method": "tools/call", "params": { "arguments": { "text": "a".repeat(20 * 1024) } } });
    let fits =
        json!({ "method": "tools/call", "params": { "arguments": { "text": "a".repeat(1024) } } });

    assert_eq!(redacted_arguments(&big), None);
    assert!(redacted_arguments(&fits).is_some());
}

#[tokio::test(start_paused = true)]
async fn finishing_the_tap_never_waits_on_a_stuck_adapter() {
    let (outer, _never_read) = mpsc::channel(1);
    let (tap, task) = tap(outer, Some(json!(1)));
    tap.send(json!({ "id": 1 })).await.unwrap();
    tap.send(json!({ "id": 1 })).await.unwrap();
    drop(tap);

    let found = finish_tap(task, Some(std::time::Duration::from_secs(5))).await;

    assert_eq!(found, None);
}

#[tokio::test]
async fn a_failed_request_does_not_wait_for_the_tap_at_all() {
    let (outer, _never_read) = mpsc::channel(1);
    let (tap, task) = tap(outer, None);
    tap.send(json!({})).await.unwrap();
    tap.send(json!({})).await.unwrap();

    assert_eq!(finish_tap(task, None).await, None);
}
