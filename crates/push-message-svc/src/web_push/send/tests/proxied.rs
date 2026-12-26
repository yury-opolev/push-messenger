//! The client with an egress proxy. Most of these tests look for a way around it: the client under
//! test finds the push service at every name, so a direct try would reach it.

use super::*;
use crate::web_push::testing::proxy::{FakeProxy, Way};

fn trusting(http: ClientBuilder, server: &PushServer) -> PushClient {
    let http = http.add_root_certificate(server.certificate.clone());
    PushClient {
        http: http.build().unwrap(),
        tokens: Tokens::new(vapid()),
    }
}

/// A client that could also reach `server` directly.
fn tempted(server: &PushServer, proxy: &FakeProxy) -> PushClient {
    let resolver = FixedResolver::new(&[&server.address.to_string()]);
    let http = proxied_client(&proxy.at("127.0.0.1"), resolver);
    trusting(http.unwrap(), server)
}

/// The client as the service makes it, with a proxy that has a name and a private address.
#[tokio::test]
async fn a_push_goes_through_the_proxy() {
    let server = PushServer::start(&[CREATED]).await;
    let proxy = FakeProxy::start(Way::To(server.address)).await;
    let address = proxy.at("localhost");
    let http = proxied_client(&address, ProxyResolver(address.clone()));

    let outcome = send(&trusting(http.unwrap(), &server)).await;

    assert_eq!(outcome, Outcome::Accepted);
    let requests = server.received();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, format!("POST {SECRET_PATH} HTTP/1.1"));
    let asked = proxy.asked();
    assert_eq!(asked.len(), 1);
    let line = format!("CONNECT {HOST}:443 HTTP/1.1\r\n");
    assert!(asked[0].starts_with(&line), "{}", asked[0]);
    let token = requests[0].header("authorization");
    assert!(!asked[0].contains(SECRET_PATH) && !asked[0].contains(token));
}

#[test]
fn the_environment_changes_nothing_beside_the_setting() {
    for exceptions in [None, Some("*")] {
        passes_beside_a_dead_proxy("proxied::a_push_goes_through_the_proxy", exceptions);
    }
}

#[tokio::test]
async fn a_proxy_that_refuses_is_not_avoided() {
    for status in [
        "HTTP/1.1 403 Forbidden",
        "HTTP/1.1 407 Proxy Authentication Required",
        "HTTP/1.1 502 Bad Gateway",
        "HTTP/1.1 302 Found",
        "not an answer",
    ] {
        let server = PushServer::start(&[CREATED]).await;
        let proxy = FakeProxy::start(Way::Refused(status)).await;

        let outcome = send(&tempted(&server, &proxy)).await;

        assert_eq!(outcome, Outcome::Unreachable, "{status}");
        assert!(!proxy.asked().is_empty());
        assert_eq!(server.connections(), 0, "{status}");
    }
}

#[tokio::test]
async fn a_proxy_that_hangs_is_left_at_the_deadline() {
    let server = PushServer::start(&[CREATED]).await;
    let proxy = FakeProxy::start(Way::Silence).await;
    let started = Instant::now();

    let outcome = send_within(&tempted(&server, &proxy), Duration::from_millis(500)).await;

    assert_eq!(outcome, Outcome::Unreachable);
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn a_proxy_that_is_not_there_is_not_avoided() {
    let server = PushServer::start(&[CREATED]).await;
    let nobody = ProxyAddress::parse(DEAD_PROXY).unwrap();
    let resolver = FixedResolver::new(&[&server.address.to_string()]);
    let client = trusting(proxied_client(&nobody, resolver).unwrap(), &server);

    assert_eq!(send(&client).await, Outcome::Unreachable);
    assert_eq!(server.connections(), 0);
}

/// The proxy could lead anywhere. The certificate has to be the one of the push service.
#[tokio::test]
async fn a_server_with_the_certificate_of_another_name_gets_nothing() {
    let server = PushServer::start_as("elsewhere.example", |_| CREATED).await;
    let proxy = FakeProxy::start(Way::To(server.address)).await;

    let outcome = send(&tempted(&server, &proxy)).await;

    assert_eq!(outcome, Outcome::Unreachable);
    assert_eq!(server.connections(), 1);
    assert_eq!(server.received().len(), 0);
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let moved = Reply::Head("HTTP/1.1 307 Temporary Redirect\r\nLocation: https://example.com/");
    let server = PushServer::start(&[moved, CREATED]).await;
    let proxy = FakeProxy::start(Way::To(server.address)).await;

    let outcome = send(&tempted(&server, &proxy)).await;

    assert_eq!(outcome, Outcome::Rejected(StatusCode::TEMPORARY_REDIRECT));
    assert_eq!(server.received().len(), 1);
    assert_eq!(proxy.asked().len(), 1);
}

#[tokio::test]
async fn speaks_only_https() {
    let server = PushServer::start(&[CREATED]).await;
    let proxy = FakeProxy::start(Way::To(server.address)).await;

    let request = tempted(&server, &proxy).http.get(format!("http://{HOST}/"));

    assert!(request.send().await.unwrap_err().is_builder());
    assert_eq!(server.connections() + proxy.asked().len(), 0);
}
