//! The legal hold requests against a local server that answers as the Blob service does.

use super::*;
use crate::sink::azure_container::tests::{container, seen};

#[tokio::test]
async fn a_hold_is_set_and_cleared_on_one_version_with_the_hold_header() {
    let answers = vec![
        (200, vec![("x-ms-legal-hold", "true")], ""),
        (200, vec![], ""),
    ];
    let (container, server) = container(answers).await;

    container.set_hold("days/0/a", "v1", true).await.unwrap();
    container.set_hold("days/0/a", "v1", false).await.unwrap();

    assert_eq!(
        seen(&server),
        [
            "PUT /trail/arch%20ive%2Bx/days/0/a?comp=legalhold&versionid=v1",
            "PUT /trail/arch%20ive%2Bx/days/0/a?comp=legalhold&versionid=v1",
        ]
    );
    let requests = server.seen.lock().unwrap();
    assert_eq!(requests[0].1["x-ms-legal-hold"], "true");
    assert_eq!(requests[1].1["x-ms-legal-hold"], "false");
    assert_eq!(requests[0].1["authorization"], "Bearer entra-token");
}

#[tokio::test]
async fn a_hold_is_read_from_the_properties_of_the_version() {
    let answers = vec![
        (200, vec![("x-ms-legal-hold", "true")], ""),
        (200, vec![("x-ms-legal-hold", "false")], ""),
        (200, vec![], ""),
    ];
    let (container, server) = container(answers).await;

    let held = container.held("days/0/a", "v1").await.unwrap();
    let cleared = container.held("days/0/a", "v1").await.unwrap();
    let silent = container.held("days/0/a", "v1").await.unwrap();

    assert_eq!((held, cleared, silent), (true, false, false));
    assert!(seen(&server)[0].starts_with("HEAD /trail/arch%20ive%2Bx/days/0/a?versionid=v1"));
}

#[tokio::test]
async fn a_refused_hold_names_the_status_and_the_code_and_nothing_else() {
    let denied = (
        403,
        vec![("x-ms-error-code", "AuthorizationPermissionMismatch")],
        "",
    );
    let (container, _server) = container(vec![denied.clone(), denied]).await;

    let set = container
        .set_hold("days/0/a", "v1", true)
        .await
        .unwrap_err();
    let read = container.held("days/0/a", "v1").await.unwrap_err();

    for error in [set.to_string(), read.to_string()] {
        assert!(error.contains("403"), "{error}");
        assert!(error.contains("AuthorizationPermissionMismatch"), "{error}");
        assert!(!error.contains("entra-token") && !error.contains("127.0.0.1"));
    }
    assert!(set.to_string().contains("days/0/a"), "{set}");
    assert!(set.to_string().contains("runAsSuperUser"), "{set}");
}

fn listed(held: Option<bool>, next: &str) -> &'static str {
    let hold = held.map_or(String::new(), |held| {
        format!("<LegalHold>{held}</LegalHold>")
    });
    let page = format!(
        "<EnumerationResults><Blobs><Blob><Name>arch ive+x/days/0/{next}a</Name>\
         <VersionId>v1</VersionId><IsCurrentVersion>true</IsCurrentVersion><Properties>\
         <Last-Modified>Mon, 21 Dec 2026 05:00:00 GMT</Last-Modified>{hold}</Properties></Blob>\
         </Blobs><NextMarker>{next}</NextMarker></EnumerationResults>"
    );
    Box::leak(page.into_boxed_str())
}

#[tokio::test]
async fn the_list_says_which_versions_are_held_and_a_page_that_fails_is_asked_again() {
    let answers = vec![
        (200, vec![], listed(Some(true), "m")),
        (503, vec![], ""),
        (200, vec![], listed(Some(false), "n")),
        (200, vec![], listed(None, "")),
    ];
    let (container, server) = container(answers).await;

    let listed = container.list("days/").await.unwrap();

    let held: Vec<(&str, bool)> = listed
        .iter()
        .map(|(one, held)| (one.name.as_str(), *held))
        .collect();
    assert_eq!(
        held,
        [
            ("days/0/ma", true),
            ("days/0/na", false),
            ("days/0/a", false)
        ]
    );
    let seen = seen(&server);
    assert_eq!(seen.len(), 4);
    assert!(
        seen[0].contains("include=versions%2Clegalhold"),
        "{}",
        seen[0]
    );
}

#[tokio::test]
async fn a_version_that_is_gone_is_not_held() {
    let (container, _server) = container(vec![(404, vec![], ""), (404, vec![], "")]).await;
    assert!(!container.held("days/0/a", "v1").await.unwrap());
    container.set_hold("days/0/a", "v1", false).await.unwrap();
}
