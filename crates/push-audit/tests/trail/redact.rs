//! Redaction: tokens, keys, credentials and URLs with query strings never enter the trail.

use push_audit::{Arguments, Destination, Label, Refusal, check_text, check_value};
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
fn a_key_that_carries_a_secret_is_refused_or_redacted() {
    let value = json!({
        "ghp_abcdefghijklmnopqrstuvwxyz0123456789": 1,
        "https://example.com/?code=1": "b",
        "path": "notes.txt",
    });

    assert_eq!(check_value(&value), Err(Refusal::ServiceToken));
    assert_eq!(
        Arguments::redacted(value).as_value(),
        &json!({ "path": "notes.txt" })
    );
}

#[test]
fn a_refused_key_is_dropped_without_touching_a_literal_redacted_key() {
    let value = json!({
        "[redacted]": "kept",
        "ghp_abcdefghijklmnopqrstuvwxyz0123456789": "gone",
    });

    assert_eq!(
        Arguments::redacted(value).as_value(),
        &json!({ "[redacted]": "kept" })
    );
}

#[test]
fn each_of_several_urls_in_one_text_is_checked() {
    let refused = [
        "http://a.example/x,http://user:pw@b.example/y",
        "http://a.example/x;http://user@b.example/",
        "http://[::1]:8080/x,http://user@[2001:db8::1]/",
        "https://[::1]/a;http://user:pw@[::2]:81/b,http://c.example/",
        "http://a.example/x,https://b.example/?q=1",
    ];
    for text in refused {
        assert_eq!(check_text(text), Err(Refusal::UrlWithSecrets), "{text}");
        let key = json!({ text: 1 });
        let value = json!({ "urls": text });
        assert_eq!(check_value(&key), Err(Refusal::UrlWithSecrets), "{text}");
        assert_eq!(check_value(&value), Err(Refusal::UrlWithSecrets), "{text}");
    }
    let clean = "http://a.example/x,http://[::1]:8080/y;https://b.example/z";
    assert_eq!(check_text(clean), Ok(()));
}

#[test]
fn a_url_with_a_bracketed_ipv6_host_is_checked_for_secrets() {
    let refused = [
        "http://[::1]:8080/x?token=abc",
        "http://[::1]:8080/x?q=1",
        "see (http://[2001:db8::1]/a#frag)",
        "http://user@[::1]/",
    ];
    for text in refused {
        assert_eq!(check_text(text), Err(Refusal::UrlWithSecrets), "{text}");
    }
    assert_eq!(check_text("http://[::1]:8080/x"), Ok(()));

    let key = json!({ "http://[::1]:8080/x?q=1": 1 });
    let value = json!({ "url": "http://[::1]:8080/x?q=1" });
    assert_eq!(check_value(&key), Err(Refusal::UrlWithSecrets));
    assert_eq!(check_value(&value), Err(Refusal::UrlWithSecrets));
    assert_eq!(Arguments::redacted(key).as_value(), &json!({}));
    assert_eq!(
        Arguments::redacted(value).as_value(),
        &json!({ "url": "[redacted]" })
    );
}

#[test]
fn a_label_is_a_short_plain_name() {
    for text in [
        "tools/call",
        "read_file",
        "gpt-4o-2024-08-06",
        "1.4.0+build.7",
    ] {
        assert_eq!(
            Label::parse(text).map(|label| label.to_string()),
            Ok(text.to_string())
        );
    }
    let long = "a".repeat(129);
    let table = [
        ("", Refusal::NotALabel),
        ("two words", Refusal::NotALabel),
        ("line\nbreak", Refusal::NotALabel),
        (long.as_str(), Refusal::NotALabel),
        (
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            Refusal::ServiceToken,
        ),
        ("password:hunter2", Refusal::SecretAssignment),
    ];
    for (text, refusal) in table {
        assert_eq!(Label::parse(text), Err(refusal), "{text}");
    }
    assert!(serde_json::from_value::<Label>(json!("two words")).is_err());
    assert_eq!(Label::parse("ok").unwrap().as_str(), "ok");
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
