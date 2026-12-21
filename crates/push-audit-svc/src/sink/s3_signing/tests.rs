//! The wire form and signature of S3 requests, checked against a SigV4 computation written
//! here from the S3 rules instead of aws-sigv4's canonical request.

use std::time::SystemTime;

use chrono::NaiveDateTime;
use sha2::{Digest, Sha256};

use super::*;

pub(crate) const SECRET: &str = "secret/key+with=signs";

pub(crate) fn credential() -> AwsCredential {
    AwsCredential {
        key_id: "access".into(),
        secret_key: SECRET.into(),
        token: Some("session-token".into()),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let pair = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
            decoded.push(u8::from_str_radix(pair, 16).unwrap());
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).unwrap()
}

/// The part of `authorization` after `label=`, up to the next comma.
fn field<'text>(authorization: &'text str, label: &str) -> &'text str {
    let start = authorization.find(&format!("{label}=")).unwrap() + label.len() + 1;
    authorization[start..].split(',').next().unwrap().trim()
}

/// Whether the SigV4 signature of a request to `url` with `headers` holds, as S3 checks it:
/// the path and query are decoded, then encoded again with the strict rules and sorted.
pub(crate) fn signature_holds(method: &str, url: &str, headers: &HeaderMap) -> bool {
    let parsed = url::Url::parse(url).unwrap();
    let path = encode(&decode(parsed.path()), true);
    let mut pairs: Vec<(String, String)> = parsed
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (encode(&decode(name), false), encode(&decode(value), false))
        })
        .collect();
    pairs.sort();
    let query: Vec<String> = pairs.iter().map(|(n, v)| format!("{n}={v}")).collect();
    let authorization = headers["authorization"].to_str().unwrap();
    let signed = field(authorization, "SignedHeaders");
    let host = parsed[url::Position::BeforeHost..url::Position::AfterPort].to_string();
    let lines: Vec<String> = signed
        .split(';')
        .map(|name| match name {
            "host" => format!("host:{host}"),
            other => format!("{other}:{}", headers[other].to_str().unwrap().trim()),
        })
        .collect();
    let canonical = format!(
        "{method}\n{path}\n{}\n{}\n\n{signed}\n{}",
        query.join("&"),
        lines.join("\n"),
        headers["x-amz-content-sha256"].to_str().unwrap()
    );
    let scope: Vec<&str> = field(authorization, "Credential").split('/').collect();
    let date = headers["x-amz-date"].to_str().unwrap();
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{date}\n{}\n{}",
        scope[1..].join("/"),
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let time = NaiveDateTime::parse_from_str(date, "%Y%m%dT%H%M%SZ").unwrap();
    let time = SystemTime::from(time.and_utc());
    let key = v4::generate_signing_key(SECRET, time, scope[2], "s3");
    let expected = v4::calculate_signature(key, to_sign.as_bytes());
    field(authorization, "Signature") == expected
}

const KEY: &str = "arch ive+x:y/lock-probe/a b+c:d~e.probe";
const QUERY: [(&str, &str); 3] = [
    ("versionId", "3/L4kqtJl40Nr8X8gdRQBpUMLUo+bcd="),
    ("key-marker", "arch ive+x:y/days/a b"),
    ("retention", ""),
];

#[test]
fn only_unreserved_bytes_stay_and_a_path_keeps_its_slashes() {
    assert_eq!(encode("a-z_0.9~", false), "a-z_0.9~");
    assert_eq!(encode("a b+c:d/e=é", false), "a%20b%2Bc%3Ad%2Fe%3D%C3%A9");
    assert_eq!(encode("a b/c+d", true), "a%20b/c%2Bd");
}

#[test]
fn the_wire_url_is_path_style_or_virtual_hosted() {
    let path_style = url::Url::parse("http://127.0.0.1:9000/trail").unwrap();
    let hosted = url::Url::parse("https://trail.minio.example").unwrap();

    assert_eq!(
        wire_url(&path_style, Some(KEY), &QUERY[..1]),
        "http://127.0.0.1:9000/trail/arch%20ive%2Bx%3Ay/lock-probe/a%20b%2Bc%3Ad~e.probe\
         ?versionId=3%2FL4kqtJl40Nr8X8gdRQBpUMLUo%2Bbcd%3D"
    );
    assert_eq!(
        wire_url(&hosted, None, &[("object-lock", "")]),
        "https://trail.minio.example/?object-lock="
    );
    assert_eq!(
        wire_url(&path_style, None, &[]),
        "http://127.0.0.1:9000/trail"
    );
}

#[test]
fn the_signature_holds_for_the_url_that_is_sent() {
    let bases = [
        "http://127.0.0.1:9000/trail",
        "https://trail.minio.example",
        "https://s3.eu-west-1.amazonaws.com/trail",
    ];
    for base in bases {
        let base = url::Url::parse(base).unwrap();
        for (method, key) in [("GET", Some(KEY)), ("DELETE", Some(KEY)), ("GET", None)] {
            let url = wire_url(&base, key, &QUERY);
            let time = SystemTime::now();
            let headers = signed_headers(
                &Unsigned::bare(method, &url),
                &credential(),
                "eu-west-1",
                time,
            )
            .unwrap();
            assert!(signature_holds(method, &url, &headers), "{method} {url}");
            let raw = url.replace("%2B", "+");
            let signed_raw = signed_headers(
                &Unsigned::bare(method, &raw),
                &credential(),
                "eu-west-1",
                time,
            );
            assert!(
                !signature_holds(method, &raw, &signed_raw.unwrap()),
                "{raw}"
            );
        }
    }
}

#[test]
fn the_credential_headers_are_sensitive_and_never_shown() {
    let url = wire_url(
        &url::Url::parse("https://trail.example").unwrap(),
        Some("a"),
        &[],
    );

    let headers = signed_headers(
        &Unsigned::bare("GET", &url),
        &credential(),
        "us-east-1",
        SystemTime::now(),
    );

    let headers = headers.unwrap();
    assert!(headers["authorization"].is_sensitive());
    assert!(headers["x-amz-security-token"].is_sensitive());
    assert!(!headers["x-amz-date"].is_sensitive());
    let shown = format!("{headers:?}");
    assert!(
        !shown.contains("session-token") && !shown.contains("Signature="),
        "{shown}"
    );
}

#[test]
fn a_url_that_cannot_be_signed_is_refused() {
    let refused = signed_headers(
        &Unsigned::bare("GET", "not a url"),
        &credential(),
        "us-east-1",
        SystemTime::now(),
    );

    assert!(matches!(refused, Err(SinkError::Request(_))));
}
