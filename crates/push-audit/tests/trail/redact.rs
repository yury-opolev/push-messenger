//! Redaction: tokens, keys, credentials and URLs with query strings never enter the trail.

use push_audit::{Arguments, Destination, Refusal, check_text};
use serde_json::json;

#[test]
fn texts_with_secrets_are_refused() {
    let table = [
        (
            "https://example.com/callback?code=abc",
            Refusal::UrlWithSecrets,
        ),
        ("see https://user:pw@example.com/", Refusal::UrlWithSecrets),
        (
            "https://example.com/#access_token=x",
            Refusal::UrlWithSecrets,
        ),
        (
            "Authorization: Bearer abcdefghijklmnop0123",
            Refusal::BearerToken,
        ),
        ("basic dXNlcjpwYXNzd29yZA==", Refusal::BearerToken),
        (
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln",
            Refusal::WebToken,
        ),
        (
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            Refusal::ServiceToken,
        ),
        ("key AKIAIOSFODNN7EXAMPLE", Refusal::ServiceToken),
        ("sk-abcdefghijklmnopqrstu", Refusal::ServiceToken),
        ("xoxb-1234-5678-abcdefgh", Refusal::ServiceToken),
        ("-----BEGIN RSA PRIVATE KEY-----", Refusal::PrivateKey),
        ("password=hunter2", Refusal::SecretAssignment),
        ("AccountName=x;AccountKey=abc==", Refusal::SecretAssignment),
        ("client_secret: abc", Refusal::SecretAssignment),
        ("{\"api_key\" : \"abc\"}", Refusal::SecretAssignment),
    ];

    for (text, refusal) in table {
        assert_eq!(check_text(text), Err(refusal), "{text}");
    }
}

#[test]
fn ordinary_texts_pass() {
    let table = [
        "hello",
        "see https://example.com/path/page",
        "the bearer of news",
        "my secret plan",
        "sk-short",
        "eyJ alone",
        "",
    ];

    for text in table {
        assert_eq!(check_text(text), Ok(()), "{text}");
    }
}

#[test]
fn arguments_lose_secrets_and_floats() {
    let arguments = Arguments::redacted(json!({
        "path": "notes.txt",
        "headers": { "Authorization": "x", "Accept": "text/plain" },
        "url": "https://example.com/?q=1",
        "limit": 10,
        "weight": 1.5,
        "list": ["ghp_abcdefghijklmnopqrstuvwxyz0123456789", true, null],
    }));

    assert_eq!(
        arguments.as_value(),
        &json!({
            "path": "notes.txt",
            "headers": { "Authorization": "[redacted]", "Accept": "text/plain" },
            "url": "[redacted]",
            "limit": 10,
            "weight": "1.5",
            "list": ["[redacted]", true, null],
        })
    );
}

#[test]
fn arguments_with_secrets_are_refused_when_read() {
    let refused = [
        json!({ "token": "abc" }),
        json!({ "note": "password=hunter2" }),
        json!({ "weight": 0.5 }),
    ];

    for value in refused {
        assert!(
            serde_json::from_value::<Arguments>(value.clone()).is_err(),
            "{value}"
        );
    }
    let clean = json!({ "token": "[redacted]", "path": "a" });
    assert_eq!(
        serde_json::from_value::<Arguments>(clean.clone())
            .unwrap()
            .as_value(),
        &clean
    );
}

#[test]
fn a_destination_keeps_only_host_and_port() {
    let table = [
        (
            "https://mcp.example.com:8443/rpc",
            Ok("mcp.example.com:8443"),
        ),
        ("mcp.example.com", Ok("mcp.example.com")),
        ("http://[2001:db8::1]:80/", Ok("[2001:db8::1]:80")),
        (
            "https://mcp.example.com/rpc?key=1",
            Err(Refusal::UrlWithSecrets),
        ),
        (
            "https://user@mcp.example.com/",
            Err(Refusal::UrlWithSecrets),
        ),
        ("not a host!", Err(Refusal::NotAHost)),
    ];

    for (text, expected) in table {
        let parsed = Destination::parse(text);
        assert_eq!(
            parsed.as_ref().map(Destination::as_str),
            expected.as_ref().map(|host| *host),
            "{text}"
        );
    }
}

#[test]
fn a_destination_is_checked_when_read() {
    assert!(serde_json::from_value::<Destination>(json!("https://x.example/?a=1")).is_err());
    assert_eq!(
        serde_json::from_value::<Destination>(json!("x.example:1"))
            .unwrap()
            .as_str(),
        "x.example:1"
    );
}

#[test]
fn a_refusal_says_what_it_found() {
    assert_eq!(
        Refusal::BearerToken.to_string(),
        "a bearer or basic credential"
    );
}
