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

    assert!(bucket.lock_configuration().await.unwrap().unwrap().enabled);
    assert_eq!(bucket.lock_configuration().await.unwrap(), None);
    let refused = bucket.lock_configuration().await.unwrap_err();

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

    let failed = bucket.lock_configuration().await.unwrap_err();

    assert!(matches!(failed, SinkError::Request(_)), "{failed}");
    for hidden in ["hidden-bucket", "session-token", "secret"] {
        assert!(!failed.to_string().contains(hidden), "{failed}");
    }
    assert_eq!(format!("{bucket:?}"), "S3Bucket");
    assert_eq!(bucket.name_of("days/a").as_deref(), Some("days/a"));
}

#[tokio::test]
async fn a_redirect_is_never_followed_with_the_signature() {
    let (bucket, server) = bucket(&[(307, ""), (200, "")]).await;

    let refused = bucket.lock_configuration().await.unwrap_err();

    assert!(refused.to_string().contains("HTTP 307"), "{refused}");
    assert_eq!(seen(&server), ["GET /trail?object-lock="]);
}
