use std::net::SocketAddr;

use super::*;

#[test]
fn takes_a_host_and_a_port() {
    for (address, host, port) in [
        (
            "http://web-push-proxy.egress.svc.cluster.local:4750",
            "web-push-proxy.egress.svc.cluster.local",
            4750,
        ),
        ("http://proxy.example.:80", "proxy.example.", 80),
        ("http://10.0.0.7:65535", "10.0.0.7", 65535),
        ("http://[fd00::7]:3128", "[fd00::7]", 3128),
    ] {
        let proxy = ProxyAddress::parse(address).unwrap();
        assert_eq!((proxy.host.as_str(), proxy.port), (host, port));
        assert_eq!(proxy.as_str(), address);
    }
    for (written, normal) in [
        ("http://Proxy.Example:4750", "http://proxy.example:4750"),
        (
            "http://[FD00:0:0:0:0:0:0:0007]:3128",
            "http://[fd00::7]:3128",
        ),
    ] {
        assert_eq!(ProxyAddress::parse(written).unwrap().as_str(), normal);
    }
}

#[test]
fn takes_no_other_form() {
    for address in [
        "",
        "proxy:4750",
        "https://proxy:4750",
        "socks5://proxy:4750",
        "HTTP://proxy:4750",
        "http://proxy",
        "http://proxy:",
        "http://:4750",
        "http://proxy:0",
        "http://proxy:+80",
        "http://proxy:080",
        "http://proxy:65536",
        "http://proxy:4750/",
        "http://proxy:4750/path",
        "http://proxy:4750?query",
        "http://proxy:4750#part",
        "http://user@proxy:4750",
        "http://user:secret@proxy:4750",
        "http://proxy:4750 ",
        " http://proxy:4750",
        "http://pro xy:4750",
        "http://pr%6fxy:4750",
        "http://10.7:4750",
        "http://1234:4750",
        "http://010.0.0.7:4750",
        "http://10.0.0.256:4750",
        "http://proxy.0x7f:4750",
        "http://[:::]:3128",
        "http://[fd00::7]x:3128",
        "http://fd00::7:3128",
        "http://a/b:4750",
    ] {
        assert_eq!(ProxyAddress::parse(address), Err(InvalidProxy), "{address}");
    }
}

async fn resolve(proxy: &str, name: &str) -> Result<Vec<SocketAddr>, String> {
    let resolver = ProxyResolver(ProxyAddress::parse(proxy).unwrap());
    match resolver.resolve(name.parse().unwrap()).await {
        Ok(addresses) => Ok(addresses.collect()),
        Err(error) => Err(error.to_string()),
    }
}

/// A proxy inside the cluster has a private address.
#[tokio::test]
async fn finds_the_proxy_at_a_private_address_and_with_its_port() {
    let addresses = resolve("http://localhost:80", "localhost").await.unwrap();

    assert!(!addresses.is_empty());
    for address in addresses {
        assert!(address.ip().is_loopback());
        assert_eq!(address.port(), 80);
    }
}

#[tokio::test]
async fn finds_no_other_name() {
    for name in ["fcm.googleapis.com", "localhost", "proxy.example.other"] {
        let error = resolve("http://proxy.example:4750", name).await;
        assert_eq!(error, Err(NotTheProxy.to_string()), "{name}");
    }
}
