use std::fs;

use super::*;
use crate::forward::post::failure;
use crate::forward::testing::{TlsEndpoint, serve_http};

#[tokio::test]
async fn a_server_with_an_untrusted_certificate_is_refused_and_the_error_names_only_the_host() {
    let server = Arc::new(TlsEndpoint::start().await);
    let url = server.url("https", "/very/secret/path");
    let received = serve_http(server, |_| 200);
    let client = http_client(&client_config(None).unwrap()).unwrap();

    let error = client.get(&url).send().await.unwrap_err();

    let text = failure("localhost", error);
    assert!(text.starts_with("localhost: "), "{text}");
    assert!(
        !text.contains("secret/path") && !text.contains("https://"),
        "{text}"
    );
    assert!(received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_server_with_a_certificate_of_the_extra_authority_is_accepted() {
    let server = Arc::new(TlsEndpoint::start().await);
    let url = server.url("https", "/");
    let _received = serve_http(server.clone(), |_| 204);
    let config = client_config(Some(server.ca.file())).unwrap();

    let status = http_client(&config)
        .unwrap()
        .get(&url)
        .send()
        .await
        .unwrap()
        .status();

    assert_eq!(status, 204);
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let server = Arc::new(TlsEndpoint::start().await);
    let url = server.url("https", "/");
    let received = serve_http(server.clone(), |_| 302);
    let config = client_config(Some(server.ca.file())).unwrap();

    let status = http_client(&config)
        .unwrap()
        .get(&url)
        .send()
        .await
        .unwrap()
        .status();

    assert_eq!(status, 302);
    assert_eq!(received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn plain_http_is_never_sent() {
    let config = client_config(None).unwrap();

    let result = http_client(&config)
        .unwrap()
        .get("http://localhost:1/")
        .send()
        .await;

    assert!(result.unwrap_err().is_builder());
}

#[test]
fn an_extra_authority_file_without_certificates_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ca.pem");
    fs::write(&path, "not a certificate").unwrap();

    assert!(client_config(Some(&path)).is_err());
    assert!(client_config(Some(&directory.path().join("absent.pem"))).is_err());
}
