use axum::http::HeaderValue;

use super::*;

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        headers.insert(*name, HeaderValue::from_str(value).unwrap());
    }
    headers
}

fn name(value: &str) -> String {
    file_name(&headers(&[("content-disposition", value)]))
        .unwrap()
        .unwrap()
}

#[test]
fn a_disposition_gives_the_extended_name_before_the_plain_one() {
    assert_eq!(
        name("attachment; filename=\"plain.pdf\"; filename*=UTF-8''Q3%20r%C3%A9sum%C3%A9.pdf"),
        "Q3 résumé.pdf"
    );
    assert_eq!(name("attachment; filename=report.pdf"), "report.pdf");
    assert_eq!(
        name(r#"attachment; filename="a;b \"c\".txt""#),
        r#"a;b "c".txt"#
    );
}

#[test]
fn a_name_that_cannot_be_read_falls_back_to_the_plain_one_or_to_nothing() {
    assert_eq!(
        name("attachment; filename=\"p.txt\"; filename*=latin1''x"),
        "p.txt"
    );
    assert_eq!(name("attachment; filename*=UTF-8''%FF"), "");
    assert_eq!(name("attachment; filename*=UTF-8''%4"), "");
    assert_eq!(name("attachment"), "");
    assert_eq!(file_name(&HeaderMap::new()).unwrap(), None);
}

#[test]
fn a_digest_is_the_sha_256_member_in_base64() {
    let encoded = STANDARD.encode([7; 32]);
    let digest_of = |value: &str| digest(&headers(&[("content-digest", value)]));
    assert_eq!(
        digest_of(&format!("sha-512=:AAAA:, sha-256=:{encoded}:")).unwrap(),
        Some(vec![7; 32])
    );
    assert_eq!(digest_of("sha-512=:AAAA:").unwrap(), None);
    assert_eq!(digest(&HeaderMap::new()).unwrap(), None);
    for bad in ["sha-256=garbage", "sha-256=:!!!:", "sha-256=:AAAA:"] {
        assert_eq!(
            digest_of(bad).unwrap_err().status(),
            StatusCode::BAD_REQUEST
        );
    }
}

#[test]
fn only_a_request_with_a_disposition_is_a_file_and_it_may_be_larger() {
    let claims = Claims {
        user: uuid::Uuid::nil(),
        device: uuid::Uuid::nil(),
        issued_at: 1,
        expires_at: 2,
    };
    let start = |request: &UploadRequest| match request.start.part.clone() {
        Some(upload_part::Part::Start(start)) => start,
        other => panic!("not a start: {other:?}"),
    };
    let image = UploadRequest::read(&HeaderMap::new(), &claims, 10).unwrap();
    assert_eq!(
        (start(&image).kind(), image.limit),
        (AttachmentKind::Image, 10)
    );
    let file = headers(&[("content-disposition", "attachment; filename=a.pdf")]);
    let file = UploadRequest::read(&file, &claims, 10).unwrap();
    assert_eq!(start(&file).kind(), AttachmentKind::File);
    assert_eq!(
        (start(&file).file_name.as_str(), file.limit),
        ("a.pdf", FILE_BODY_LIMIT)
    );
    let long = headers(&[("content-length", "11")]);
    assert_eq!(
        UploadRequest::read(&long, &claims, 10)
            .err()
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[test]
fn a_file_may_be_up_to_two_hundred_fifty_mebibytes() {
    let claims = Claims {
        user: uuid::Uuid::nil(),
        device: uuid::Uuid::nil(),
        issued_at: 1,
        expires_at: 2,
    };
    let file = |length: &str| {
        let pairs = [
            ("content-disposition", "attachment; filename=a.pdf"),
            ("content-length", length),
        ];
        UploadRequest::read(&headers(&pairs), &claims, 10)
    };
    assert!(file("262144000").is_ok());
    assert_eq!(
        file("262144001").err().unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}
