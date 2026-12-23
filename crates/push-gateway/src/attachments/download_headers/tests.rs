use super::*;

fn head(kind: AttachmentKind, file_name: &str) -> DownloadHead {
    DownloadHead {
        media_type: "application/pdf".to_owned(),
        size: 7,
        link_expires_at: 0,
        kind: kind.into(),
        file_name: file_name.to_owned(),
        sha256: vec![1; 32],
        total_size: 7,
        ..DownloadHead::default()
    }
}

fn value(headers: &HeaderMap, name: &str) -> String {
    headers[name].to_str().unwrap().to_owned()
}

#[test]
fn a_name_is_sent_as_a_quoted_fallback_and_an_rfc_8187_name() {
    assert_eq!(
        content_disposition("Q3 report.pdf"),
        "attachment; filename=\"Q3 report.pdf\"; filename*=UTF-8''Q3%20report.pdf"
    );
    assert_eq!(
        content_disposition("r\u{e9}sum\u{e9} \"v2\"\\.pdf"),
        "attachment; filename=\"r_sum_ _v2__.pdf\"; \
         filename*=UTF-8''r%C3%A9sum%C3%A9%20%22v2%22%5C.pdf"
    );
    assert_eq!(
        content_disposition("a'b(c)*;,.pdf"),
        "attachment; filename=\"a'b(c)*;,.pdf\"; filename*=UTF-8''a%27b%28c%29%2A%3B%2C.pdf"
    );
}

#[test]
fn a_file_is_an_attachment_in_a_sandbox_that_no_one_caches() {
    let headers = download_headers(
        &head(AttachmentKind::File, "a.pdf"),
        HeaderValue::from_static("application/pdf"),
        300,
    );
    assert!(value(&headers, "content-disposition").starts_with("attachment;"));
    assert_eq!(
        value(&headers, "content-security-policy"),
        "sandbox; default-src 'none'"
    );
    assert_eq!(value(&headers, "cache-control"), "private, no-store");
    assert_eq!(value(&headers, "x-content-type-options"), "nosniff");
    assert_eq!(value(&headers, "content-length"), "7");
}

#[test]
fn an_unknown_kind_is_treated_as_a_file() {
    let headers = download_headers(
        &DownloadHead {
            kind: 0,
            ..head(AttachmentKind::File, "a.pdf")
        },
        HeaderValue::from_static("application/pdf"),
        300,
    );
    assert!(value(&headers, "content-disposition").starts_with("attachment;"));
    assert_eq!(
        value(&headers, "content-security-policy"),
        "sandbox; default-src 'none'"
    );
    assert_eq!(value(&headers, "cache-control"), "private, no-store");
}

#[test]
fn an_image_is_inline_and_cached_until_its_link_expires() {
    let headers = download_headers(
        &head(AttachmentKind::Image, ""),
        HeaderValue::from_static("image/png"),
        300,
    );
    assert_eq!(value(&headers, "content-disposition"), "inline");
    assert_eq!(value(&headers, "cache-control"), "private, max-age=300");
    assert_eq!(
        value(&headers, "content-security-policy"),
        "default-src 'none'; img-src 'self'"
    );
}

#[test]
fn the_digest_is_the_sha_256_in_both_digest_headers_when_one_is_stored() {
    let sent = head(AttachmentKind::File, "a.pdf");
    let media = HeaderValue::from_static("application/pdf");
    let headers = download_headers(&sent, media.clone(), 0);
    let expected = format!("sha-256=:{}:", STANDARD.encode([1; 32]));
    assert_eq!(value(&headers, "content-digest"), expected);
    assert_eq!(value(&headers, "repr-digest"), expected);

    let without = DownloadHead {
        sha256: Vec::new(),
        ..sent
    };
    let headers = download_headers(&without, media, 0);
    assert!(!headers.contains_key("content-digest") && !headers.contains_key("repr-digest"));
}
