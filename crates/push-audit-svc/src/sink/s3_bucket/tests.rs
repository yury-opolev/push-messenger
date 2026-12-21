//! The signed requests against a server that answers as S3 would. It checks each signature
//! as S3 does, against the request it received.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method as AxumMethod, StatusCode as AxumStatus, Uri, header};
use object_store::StaticCredentialProvider;

use super::*;
use crate::sink::s3_signing::tests::{credential, signature_holds};

/// What the fake server saw and still has to answer.
#[derive(Default)]
struct Server {
    answers: Mutex<VecDeque<(u16, String)>>,
    seen: Mutex<Vec<(String, HeaderMap)>>,
}

async fn answer(
    State(server): State<Arc<Server>>,
    method: AxumMethod,
    uri: Uri,
    headers: HeaderMap,
) -> (AxumStatus, [(header::HeaderName, &'static str); 1], String) {
    let host = headers["host"].to_str().unwrap().to_string();
    let holds = signature_holds(method.as_str(), &format!("http://{host}{uri}"), &headers);
    server
        .seen
        .lock()
        .unwrap()
        .push((format!("{method} {uri}"), headers));
    let (status, body) = match holds {
        true => server.answers.lock().unwrap().pop_front().unwrap(),
        false => (
            403,
            "<Error><Code>SignatureDoesNotMatch</Code></Error>".into(),
        ),
    };
    let moved = [(header::LOCATION, "/elsewhere")];
    (AxumStatus::from_u16(status).unwrap(), moved, body)
}

/// A bucket `trail` with the prefix `archive` on a local server that gives `answers` in turn.
async fn bucket(answers: &[(u16, &str)]) -> (S3Bucket, Arc<Server>) {
    let server = Arc::new(Server::default());
    let queued = answers
        .iter()
        .map(|(status, body)| (*status, body.to_string()));
    server.answers.lock().unwrap().extend(queued);
    let app = Router::new().fallback(answer).with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let credentials = Arc::new(StaticCredentialProvider::new(credential()));
    let base = Url::parse(&format!("http://{address}/trail")).unwrap();
    let bucket = S3Bucket::new(base, "/arch ive+x:y/", "eu-west-1".into(), credentials).unwrap();
    (bucket, server)
}

fn seen(server: &Server) -> Vec<String> {
    let seen = server.seen.lock().unwrap();
    seen.iter().map(|(request, _)| request.clone()).collect()
}

const DENIED: &str = "<Error><Code>AccessDenied</Code></Error>";

#[tokio::test]
async fn versions_are_listed_page_by_page_within_the_prefix() {
    let first = "<ListVersionsResult><IsTruncated>true</IsTruncated>\
        <NextKeyMarker>arch ive+x:y/days/b</NextKeyMarker><NextVersionIdMarker>v2+/=</NextVersionIdMarker>\
        <Version><Key>arch ive+x:y/days/a</Key><VersionId>v1</VersionId></Version>\
        <Version><Key>archived/x</Key><VersionId>v9</VersionId></Version></ListVersionsResult>";
    let second = "<ListVersionsResult><IsTruncated>false</IsTruncated>\
        <DeleteMarker><Key>arch ive+x:y/days/b</Key><VersionId>v3</VersionId></DeleteMarker>\
        </ListVersionsResult>";
    let (bucket, server) = bucket(&[(200, first), (200, second)]).await;

    let versions = bucket.versions("days/").await.unwrap();

    let names: Vec<(&str, bool)> = versions
        .iter()
        .map(|version| (version.name.as_str(), version.delete_marker))
        .collect();
    assert_eq!(names, [("days/a", false), ("days/b", true)]);
    assert_eq!(
        seen(&server),
        [
            "GET /trail?versions=&prefix=arch%20ive%2Bx%3Ay%2Fdays%2F",
            "GET /trail?versions=&prefix=arch%20ive%2Bx%3Ay%2Fdays%2F\
             &key-marker=arch%20ive%2Bx%3Ay%2Fdays%2Fb&version-id-marker=v2%2B%2F%3D",
        ]
    );
    let requests = server.seen.lock().unwrap();
    let headers = &requests[0].1;
    let authorization = headers["authorization"].to_str().unwrap();
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=access/"));
    assert!(authorization.contains("/eu-west-1/s3/aws4_request"));
    assert_eq!(headers["x-amz-security-token"], "session-token");
    assert!(headers.contains_key("x-amz-content-sha256"));
}

#[tokio::test]
async fn a_page_that_repeats_or_an_error_ends_the_list() {
    let looping = "<ListVersionsResult><IsTruncated>true</IsTruncated>\
        <NextKeyMarker>k</NextKeyMarker><NextVersionIdMarker>v</NextVersionIdMarker>\
        </ListVersionsResult>";
    let (bucket, _server) = bucket(&[(200, looping), (200, looping), (403, DENIED)]).await;

    let repeated = bucket.versions("days/").await.unwrap_err();
    let denied = bucket.versions("days/").await.unwrap_err();

    assert!(
        repeated.to_string().contains("repeats a page"),
        "{repeated}"
    );
    assert!(
        denied.to_string().contains("HTTP 403: AccessDenied"),
        "{denied}"
    );
}

#[tokio::test]
async fn the_lock_settings_are_read_or_missing() {
    let locked = "<ObjectLockConfiguration><ObjectLockEnabled>Enabled</ObjectLockEnabled>\
        </ObjectLockConfiguration>";
    let missing = "<Error><Code>ObjectLockConfigurationNotFoundError</Code></Error>";
    let answers = [
        (200, locked),
        (404, missing),
        (404, "<Error><Code>NoSuchBucket</Code></Error>"),
    ];
    let (bucket, server) = bucket(&answers).await;

    assert!(
        matches!(bucket.lock_settings().await.unwrap(), LockSettings::ObjectLock(Some(lock)) if lock.enabled)
    );
    assert_eq!(
        bucket.lock_settings().await.unwrap(),
        LockSettings::ObjectLock(None)
    );
    let refused = bucket.lock_settings().await.unwrap_err();

    assert!(refused.to_string().contains("NoSuchBucket"), "{refused}");
    assert_eq!(seen(&server)[0], "GET /trail?object-lock=");
}

#[tokio::test]
async fn the_retention_of_a_version_is_read_or_missing() {
    let kept = "<Retention><Mode>COMPLIANCE</Mode>\
        <RetainUntilDate>2027-12-21T05:00:00Z</RetainUntilDate></Retention>";
    let missing = "<Error><Code>NoSuchObjectLockConfiguration</Code></Error>";
    let (bucket, server) = bucket(&[(200, kept), (404, missing), (500, "")]).await;

    let retention = bucket.retention("lock-probe/p q+r", "v1/+=").await.unwrap();
    assert_eq!(retention.unwrap().mode, "COMPLIANCE");
    assert_eq!(bucket.retention("lock-probe/p", "v1").await.unwrap(), None);
    let failed = bucket.retention("lock-probe/p", "v1").await.unwrap_err();

    assert!(
        failed.to_string().contains("HTTP 500: no error code"),
        "{failed}"
    );
    assert_eq!(
        seen(&server)[0],
        "GET /trail/arch%20ive%2Bx%3Ay/lock-probe/p%20q%2Br?retention=&versionId=v1%2F%2B%3D"
    );
}

#[tokio::test]
async fn deleting_a_version_is_done_refused_or_failed() {
    let worm = "<Error><Code>InvalidRequest</Code>\
                <Message>Object is WORM protected and cannot be overwritten</Message></Error>";
    let answers = [(204, ""), (403, DENIED), (400, worm), (404, "")];
    let (bucket, server) = bucket(&answers).await;

    let deleted = bucket.delete_version("lock-probe/p", "v1").await.unwrap();
    let refused = bucket.delete_version("lock-probe/p", "v1").await.unwrap();
    let protected = bucket.delete_version("lock-probe/p", "v1").await.unwrap();
    let failed = bucket.delete_version("lock-probe/p", "v1").await;

    assert_eq!(
        (deleted, refused, protected),
        (
            VersionDelete::Deleted,
            VersionDelete::Refused,
            VersionDelete::Refused
        )
    );
    assert!(matches!(failed, Err(SinkError::Request(_))));
    assert_eq!(
        seen(&server)[0],
        "DELETE /trail/arch%20ive%2Bx%3Ay/lock-probe/p?versionId=v1"
    );
}

#[tokio::test]
async fn an_unreachable_bucket_fails_without_showing_its_url() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let credentials = Arc::new(StaticCredentialProvider::new(credential()));
    let base = Url::parse(&format!("http://{address}/hidden-bucket")).unwrap();
    let bucket = S3Bucket::new(base, "", "us-east-1".into(), credentials).unwrap();

    let failed = bucket.lock_settings().await.unwrap_err();

    assert!(matches!(failed, SinkError::Request(_)), "{failed}");
    for hidden in ["hidden-bucket", "session-token", "secret"] {
        assert!(!failed.to_string().contains(hidden), "{failed}");
    }
    assert_eq!(format!("{bucket:?}"), "S3Bucket");
    let base = Url::parse("http://127.0.0.1:9/trail").unwrap();
    let credentials = Arc::new(StaticCredentialProvider::new(credential()));
    let bad_prefix = S3Bucket::new(base, "a//b", "us-east-1".into(), credentials);
    assert!(matches!(bad_prefix, Err(SinkError::Open(_))));
    assert_eq!(bucket.prefix.name_of("days/a").as_deref(), Some("days/a"));
}

#[tokio::test]
async fn a_redirect_is_never_followed_with_the_signature() {
    let (bucket, server) = bucket(&[(307, ""), (200, "")]).await;

    let refused = bucket.lock_settings().await.unwrap_err();

    assert!(refused.to_string().contains("HTTP 307"), "{refused}");
    assert_eq!(seen(&server), ["GET /trail?object-lock="]);
}

/// Answers a PUT with version `v1` and any other request with a retention, and records the
/// path of each request. A signed request whose signature does not hold is refused.
async fn store_and_bucket(
    State(seen): State<Arc<Mutex<Vec<String>>>>,
    method: AxumMethod,
    uri: Uri,
    headers: HeaderMap,
) -> (AxumStatus, HeaderMap, String) {
    seen.lock()
        .unwrap()
        .push(format!("{method} {}", uri.path()));
    let mut answer = HeaderMap::new();
    if method == AxumMethod::PUT {
        answer.insert(header::ETAG, "\"e\"".parse().unwrap());
        answer.insert("x-amz-version-id", "v1".parse().unwrap());
        return (AxumStatus::OK, answer, String::new());
    }
    let host = headers["host"].to_str().unwrap().to_string();
    if !signature_holds(method.as_str(), &format!("http://{host}{uri}"), &headers) {
        return (AxumStatus::FORBIDDEN, answer, String::new());
    }
    let retention = "<Retention><Mode>COMPLIANCE</Mode>\
        <RetainUntilDate>2027-12-21T05:00:00Z</RetainUntilDate></Retention>";
    (AxumStatus::OK, answer, retention.into())
}

#[tokio::test]
async fn the_store_and_the_signed_requests_reach_the_same_key_under_an_escaped_prefix() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .fallback(store_and_bucket)
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("access"), "access").unwrap();
    std::fs::write(
        folder.path().join("secret"),
        crate::sink::s3_signing::tests::SECRET,
    )
    .unwrap();
    let options = crate::sink::S3Options {
        endpoint: Some(format!("http://{address}")),
        credentials: Some((
            folder.path().join("access"),
            folder.path().join("secret"),
            None,
        )),
        ..crate::sink::S3Options::default()
    };
    let store = crate::sink::open_archive("s3://trail/archive%20west", &options)
        .await
        .unwrap();

    let version = store
        .create_version("lock-probe/p", b"probe".to_vec())
        .await;
    let version = version.unwrap().unwrap();
    let retention = store
        .bucket()
        .unwrap()
        .retention("lock-probe/p", &version)
        .await;

    assert_eq!(retention.unwrap().unwrap().mode, "COMPLIANCE");
    let seen = seen.lock().unwrap();
    assert_eq!(
        *seen,
        [
            "PUT /trail/archive%2520west/lock-probe/p",
            "GET /trail/archive%2520west/lock-probe/p",
        ]
    );
}

#[tokio::test]
async fn a_retention_is_extended_refused_or_failed_with_a_signed_body() {
    let worm = "<Error><Code>InvalidRequest</Code>\
                <Message>Object is WORM protected and cannot be overwritten</Message></Error>";
    let answers = [(200, ""), (403, DENIED), (400, worm), (500, "")];
    let (bucket, server) = bucket(&answers).await;
    let until = "2027-12-21T05:00:00Z".parse().unwrap();

    let mut answered = Vec::new();
    for _ in 0..3 {
        answered.push(
            bucket
                .extend_retention("lock-probe/p", "v1/+", until)
                .await
                .unwrap(),
        );
    }
    let failed = bucket.extend_retention("lock-probe/p", "v1/+", until).await;

    assert_eq!(
        answered,
        [Extension::Extended, Extension::Refused, Extension::Refused]
    );
    assert!(matches!(failed, Err(SinkError::Request(_))));
    assert_eq!(
        seen(&server)[0],
        "PUT /trail/arch%20ive%2Bx%3Ay/lock-probe/p?retention=&versionId=v1%2F%2B"
    );
    let requests = server.seen.lock().unwrap();
    let headers = &requests[0].1;
    assert!(headers.contains_key("content-md5"));
    let signed = headers["authorization"].to_str().unwrap();
    assert!(signed.contains("content-md5"), "{signed}");
    assert!(retention_body(until).contains("<RetainUntilDate>2027-12-21T05:00:00.000Z<"));
}

#[tokio::test]
async fn the_probe_changes_are_signed_and_never_refused_for_a_lock() {
    let answers = [(204, ""), (403, DENIED), (200, ""), (403, DENIED)];
    let (bucket, server) = bucket(&answers).await;

    let deleted = bucket.delete_current("lock-probe/p").await.unwrap();
    let denied = bucket.delete_current("lock-probe/p").await.unwrap_err();
    let written = bucket
        .replace("lock-probe/p", b"new".to_vec())
        .await
        .unwrap();
    let refused = bucket
        .replace("lock-probe/p", b"new".to_vec())
        .await
        .unwrap_err();

    assert_eq!((deleted, written), (Change::Done(None), Change::Done(None)));
    for error in [denied, refused] {
        assert!(
            error.to_string().contains("HTTP 403: AccessDenied"),
            "{error}"
        );
    }
    assert_eq!(
        seen(&server)[..3],
        [
            "DELETE /trail/arch%20ive%2Bx%3Ay/lock-probe/p",
            "DELETE /trail/arch%20ive%2Bx%3Ay/lock-probe/p",
            "PUT /trail/arch%20ive%2Bx%3Ay/lock-probe/p",
        ]
    );
    let requests = server.seen.lock().unwrap();
    assert!(requests[2].1.contains_key("content-md5"));
    assert_eq!(bucket.provider(), Provider::S3);
}
