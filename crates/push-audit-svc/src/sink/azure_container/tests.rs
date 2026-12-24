//! The Azure requests against a local server that answers as a container with version-level
//! immutability would, as recorded from the Blob service's documentation. It proves nothing
//! about Azure's WORM storage; it checks the requests and how each answer is read.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{
    HeaderMap, HeaderName, HeaderValue, Method as AxumMethod, StatusCode as Status, Uri,
};
use object_store::StaticCredentialProvider;

use super::*;

/// Whether Azure refuses the request with 411: a write without a body has to say so.
fn needs_length(method: &AxumMethod, headers: &HeaderMap) -> bool {
    *method == AxumMethod::PUT && !headers.contains_key("content-length")
}

/// One answer: status, headers and body.
pub(in crate::sink) type Canned = (u16, Vec<(&'static str, &'static str)>, &'static str);

/// What the fake server saw and still has to answer.
#[derive(Default)]
pub(in crate::sink) struct Server {
    answers: Mutex<VecDeque<Canned>>,
    pub(in crate::sink) seen: Mutex<Vec<(String, HeaderMap, Bytes)>>,
}

async fn answer(
    State(server): State<Arc<Server>>,
    method: AxumMethod,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (Status, HeaderMap, &'static str) {
    if needs_length(&method, &headers) {
        return (Status::LENGTH_REQUIRED, HeaderMap::new(), "");
    }
    let request = format!("{method} {uri}");
    server.seen.lock().unwrap().push((request, headers, body));
    let canned = server.answers.lock().unwrap().pop_front();
    let (status, canned, body) = canned.unwrap_or((500, vec![], "no answer is left"));
    let mut headers = HeaderMap::new();
    for (name, value) in canned {
        let name = HeaderName::from_static(name);
        headers.insert(name, HeaderValue::from_static(value));
    }
    (Status::from_u16(status).unwrap(), headers, body)
}

fn token(credential: AzureCredential) -> AzureCredentialProvider {
    Arc::new(StaticCredentialProvider::new(credential))
}

/// The container `trail` with the prefix `arch ive+x` on a local server that gives `answers`.
pub(in crate::sink) async fn container(answers: Vec<Canned>) -> (AzureContainer, Arc<Server>) {
    let server = Arc::new(Server::default());
    server.answers.lock().unwrap().extend(answers);
    let app = Router::new().fallback(answer).with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = Url::parse(&format!("http://{address}/trail")).unwrap();
    let credentials = token(AzureCredential::BearerToken("entra-token".into()));
    let container = AzureContainer::new(base, "/arch ive+x/", credentials).unwrap();
    (container, server)
}

pub(in crate::sink) fn seen(server: &Server) -> Vec<String> {
    let seen = server.seen.lock().unwrap();
    seen.iter().map(|(request, _, _)| request.clone()).collect()
}

const IMMUTABLE_ANSWER: (&str, &str) = ("x-ms-error-code", "BlobImmutableDueToPolicy");

fn blob(name: &str, version: &str, current: bool) -> String {
    let current = match current {
        true => "<IsCurrentVersion>true</IsCurrentVersion>",
        false => "",
    };
    format!(
        "<Blob><Name>{name}</Name><VersionId>{version}</VersionId>{current}<Properties>\
         <Last-Modified>Mon, 21 Dec 2026 05:00:00 GMT</Last-Modified></Properties></Blob>"
    )
}

fn page(blobs: &[String], next: &str) -> &'static str {
    let page = format!(
        "<EnumerationResults><Blobs>{}</Blobs><NextMarker>{next}</NextMarker>\
         </EnumerationResults>",
        blobs.concat()
    );
    Box::leak(page.into_boxed_str())
}

#[tokio::test]
async fn versions_are_listed_page_by_page_and_a_deleted_blob_is_hidden() {
    let first = page(
        &[
            blob("arch ive+x/days/a", "v1", true),
            blob("archived/x", "v9", true),
        ],
        "m+2",
    );
    let second = page(&[blob("arch ive+x/days/b", "v2", false)], "");
    let (container, server) = container(vec![(200, vec![], first), (200, vec![], second)]).await;

    let versions = container.versions("days/").await.unwrap();

    assert_eq!(
        bucket::sole_version(&versions, "days/a").unwrap().unwrap(),
        "v1"
    );
    let hidden = bucket::sole_version(&versions, "days/b").unwrap_err();
    assert!(matches!(hidden, SinkError::Hidden(_)), "{hidden}");
    assert_eq!(bucket::names(versions), ["days/a", "days/b"]);
    assert_eq!(
        seen(&server),
        [
            "GET /trail?restype=container&comp=list&include=versions\
             &prefix=arch%20ive%2Bx%2Fdays%2F",
            "GET /trail?restype=container&comp=list&include=versions\
             &prefix=arch%20ive%2Bx%2Fdays%2F&marker=m%2B2",
        ]
    );
    let requests = server.seen.lock().unwrap();
    let headers = &requests[0].1;
    assert_eq!(headers["authorization"], "Bearer entra-token");
    assert_eq!(headers["x-ms-version"], API_VERSION);
    assert!(headers["x-ms-date"].to_str().unwrap().ends_with(" GMT"));
}

#[tokio::test]
async fn a_page_that_repeats_or_an_error_ends_the_list() {
    let looping = page(&[], "same");
    // One server for each case, so that no pooled connection or answer carries over.
    let (repeating, _) = container(vec![(200, vec![], looping), (200, vec![], looping)]).await;
    let (denying, _) = container(vec![(
        403,
        vec![("x-ms-error-code", "AuthorizationPermissionMismatch")],
        "",
    )])
    .await;

    let repeated = repeating.versions("days/").await.unwrap_err();
    let denied = denying.versions("days/").await.unwrap_err();

    assert!(
        repeated.to_string().contains("repeats a page"),
        "{repeated}"
    );
    let denied = denied.to_string();
    assert!(
        denied.contains("HTTP 403: AuthorizationPermissionMismatch"),
        "{denied}"
    );
}

#[tokio::test]
async fn the_container_says_whether_it_supports_version_level_immutability() {
    let answers = vec![
        (200, vec![(VERSION_LEVEL, "true")], ""),
        (200, vec![(VERSION_LEVEL, "false")], ""),
        (200, vec![], ""),
        (404, vec![], "<Error><Code>ContainerNotFound</Code></Error>"),
    ];
    let (container, server) = container(answers).await;

    let mut settings = Vec::new();
    for _ in 0..3 {
        settings.push(container.lock_settings().await.unwrap());
    }
    let missing = container.lock_settings().await.unwrap_err();

    assert_eq!(
        settings,
        [
            LockSettings::VersionLevel(Some(true)),
            LockSettings::VersionLevel(Some(false)),
            LockSettings::VersionLevel(None),
        ]
    );
    assert!(
        missing.to_string().contains("ContainerNotFound"),
        "{missing}"
    );
    assert_eq!(seen(&server)[0], "GET /trail?restype=container");
}

#[tokio::test]
async fn the_policy_of_a_version_is_read_from_its_properties() {
    let until = (
        "x-ms-immutability-policy-until-date",
        "Tue, 21 Dec 2027 05:00:00 GMT",
    );
    let answers = vec![
        (
            200,
            vec![until, ("x-ms-immutability-policy-mode", "locked")],
            "",
        ),
        (
            200,
            vec![until, ("x-ms-immutability-policy-mode", "unlocked")],
            "",
        ),
        (200, vec![], ""),
        (
            200,
            vec![until, ("x-ms-immutability-policy-mode", "other")],
            "",
        ),
        (
            200,
            vec![("x-ms-immutability-policy-until-date", "soon")],
            "",
        ),
        (404, vec![("x-ms-error-code", "BlobNotFound")], ""),
    ];
    let (container, server) = container(answers).await;
    let version = "2026-12-21T05:00:00.0000000Z";

    let locked = container
        .retention("lock-probe/p q", version)
        .await
        .unwrap();
    let unlocked = container.retention("lock-probe/p", version).await.unwrap();
    let none = container.retention("lock-probe/p", version).await.unwrap();
    let mut failed = Vec::new();
    for _ in 0..3 {
        failed.push(
            container
                .retention("lock-probe/p", version)
                .await
                .unwrap_err(),
        );
    }

    let locked = locked.unwrap();
    assert_eq!(locked.mode, "Locked");
    assert_eq!(
        locked.retain_until,
        "2027-12-21T05:00:00Z".parse::<DateTime<Utc>>().unwrap()
    );
    assert_eq!(unlocked.unwrap().mode, "Unlocked");
    assert_eq!(none, None);
    assert!(
        failed[2].to_string().contains("HTTP 404: BlobNotFound"),
        "{}",
        failed[2]
    );
    assert_eq!(
        seen(&server)[0],
        "HEAD /trail/arch%20ive%2Bx/lock-probe/p%20q?versionid=2026-12-21T05%3A00%3A00.0000000Z"
    );
}

#[tokio::test]
async fn a_delete_or_a_write_is_done_or_refused_by_the_policy() {
    let answers = vec![
        (202, vec![], ""),
        (409, vec![IMMUTABLE_ANSWER], ""),
        (409, vec![("x-ms-error-code", "LeaseIdMissing")], ""),
        (201, vec![("x-ms-version-id", "v2")], ""),
        (
            409,
            vec![],
            "<Error><Code>BlobImmutableDueToPolicy</Code></Error>",
        ),
        (500, vec![], ""),
    ];
    let (container, server) = container(answers).await;

    let deleted = container.delete_current("lock-probe/p").await.unwrap();
    let refused = container.delete_current("lock-probe/p").await.unwrap();
    let leased = container.delete_current("lock-probe/p").await.unwrap_err();
    let written = container
        .replace("lock-probe/p", b"new".to_vec())
        .await
        .unwrap();
    let kept = container
        .replace("lock-probe/p", b"new".to_vec())
        .await
        .unwrap();
    let failed = container
        .replace("lock-probe/p", b"new".to_vec())
        .await
        .unwrap_err();

    assert_eq!((deleted, refused), (Change::Done(None), Change::Refused));
    assert!(leased.to_string().contains("LeaseIdMissing"), "{leased}");
    assert_eq!(written, Change::Done(Some("v2".into())));
    assert_eq!(kept, Change::Refused);
    assert!(
        failed.to_string().contains("HTTP 500: no error code"),
        "{failed}"
    );
    let requests = server.seen.lock().unwrap();
    assert_eq!(requests[0].0, "DELETE /trail/arch%20ive%2Bx/lock-probe/p");
    assert_eq!(requests[3].0, "PUT /trail/arch%20ive%2Bx/lock-probe/p");
    assert_eq!(requests[3].1["x-ms-blob-type"], "BlockBlob");
    assert_eq!(requests[3].2.as_ref(), b"new");
}

#[tokio::test]
async fn a_policy_is_extended_in_locked_mode_or_refused() {
    let answers = vec![
        (200, vec![], ""),
        (
            403,
            vec![("x-ms-error-code", "AuthorizationPermissionMismatch")],
            "",
        ),
        (
            409,
            vec![("x-ms-error-code", "ImmutabilityPolicyLocked")],
            "",
        ),
        (500, vec![], ""),
    ];
    let (container, server) = container(answers).await;
    let until = "2027-12-21T05:00:00Z".parse().unwrap();

    let mut answered = Vec::new();
    for _ in 0..3 {
        answered.push(
            container
                .extend_retention("days/a", "v1", until)
                .await
                .unwrap(),
        );
    }
    let failed = container.extend_retention("days/a", "v1", until).await;

    assert_eq!(
        answered,
        [Extension::Extended, Extension::Refused, Extension::Refused]
    );
    assert!(matches!(failed, Err(SinkError::Request(_))));
    let requests = server.seen.lock().unwrap();
    let (request, headers, _) = &requests[0];
    assert_eq!(
        request,
        "PUT /trail/arch%20ive%2Bx/days/a?comp=immutabilityPolicies&versionid=v1"
    );
    assert_eq!(
        headers["x-ms-immutability-policy-until-date"],
        "Tue, 21 Dec 2027 05:00:00 GMT"
    );
    assert_eq!(headers["x-ms-immutability-policy-mode"], "Locked");
}

#[tokio::test]
async fn deleting_a_version_is_done_refused_or_failed() {
    let answers = vec![
        (202, vec![], ""),
        (403, vec![], ""),
        (409, vec![IMMUTABLE_ANSWER], ""),
        (404, vec![("x-ms-error-code", "BlobNotFound")], ""),
    ];
    let (container, server) = container(answers).await;

    let mut answered = Vec::new();
    for _ in 0..3 {
        answered.push(
            container
                .delete_version("lock-probe/p", "v1")
                .await
                .unwrap(),
        );
    }
    let failed = container.delete_version("lock-probe/p", "v1").await;

    assert_eq!(
        answered,
        [
            VersionDelete::Deleted,
            VersionDelete::Refused,
            VersionDelete::Refused
        ]
    );
    assert!(matches!(failed, Err(SinkError::Request(_))));
    assert_eq!(
        seen(&server)[0],
        "DELETE /trail/arch%20ive%2Bx/lock-probe/p?versionid=v1"
    );
}

#[tokio::test]
async fn only_an_entra_token_is_sent_and_no_redirect_is_followed() {
    let (container, server) = container(vec![(307, vec![("location", "/elsewhere")], "")]).await;
    let moved = container.lock_settings().await.unwrap_err();
    assert!(moved.to_string().contains("HTTP 307"), "{moved}");
    assert_eq!(seen(&server).len(), 1);

    let base = Url::parse("http://127.0.0.1:9/hidden-container").unwrap();
    let shared = token(AzureCredential::SASToken(vec![(
        "sig".into(),
        "secret".into(),
    )]));
    let refused = AzureContainer::new(base, "", shared).unwrap();
    let error = refused.lock_settings().await.unwrap_err().to_string();
    assert!(error.contains("not an Entra ID token"), "{error}");
    assert!(
        !error.contains("secret") && !error.contains("hidden-container"),
        "{error}"
    );
    assert_eq!(format!("{refused:?}"), "AzureContainer");
    assert_eq!(refused.provider(), Provider::Azure);
}

#[tokio::test]
async fn an_unreachable_container_fails_without_showing_its_url() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let base = Url::parse(&format!("http://{address}/hidden-container")).unwrap();
    let credentials = token(AzureCredential::BearerToken("entra-token".into()));
    let container = AzureContainer::new(base, "", credentials).unwrap();

    let failed = container.versions("days/").await.unwrap_err();

    assert!(matches!(failed, SinkError::Request(_)), "{failed}");
    for hidden in ["hidden-container", "entra-token"] {
        assert!(!failed.to_string().contains(hidden), "{failed}");
    }
}
