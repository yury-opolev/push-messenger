use super::super::testing::FixedResolver;
use super::*;

async fn resolve(resolver: &dyn Resolve, name: &str) -> Result<Vec<SocketAddr>, String> {
    match resolver.resolve(name.parse().unwrap()).await {
        Ok(addresses) => Ok(addresses.collect()),
        Err(error) => Err(error.to_string()),
    }
}

fn public(addresses: &[&str]) -> PublicResolver<FixedResolver> {
    PublicResolver(FixedResolver::new(addresses))
}

#[tokio::test]
async fn keeps_only_public_addresses() {
    let resolver = public(&[
        "10.0.0.1:443",
        "142.250.74.10:443",
        "[fd00::1]:443",
        "[2606:4700::1111]:443",
    ]);

    let addresses = resolve(&resolver, "push.example").await.unwrap();

    let expected: [SocketAddr; 2] = [
        "142.250.74.10:443".parse().unwrap(),
        "[2606:4700::1111]:443".parse().unwrap(),
    ];
    assert_eq!(addresses, expected);
}

#[tokio::test]
async fn fails_when_no_public_address_is_left() {
    for addresses in [&[][..], &["127.0.0.1:443", "[::ffff:10.0.0.1]:443"]] {
        let error = resolve(&public(addresses), "push.example").await;
        assert_eq!(error, Err("the name has no public address".to_owned()));
    }
}

#[tokio::test]
async fn the_system_resolver_asks_for_the_https_port() {
    let addresses = resolve(&SystemResolver, "localhost").await.unwrap();

    assert!(!addresses.is_empty());
    for address in addresses {
        assert!(address.ip().is_loopback());
        assert_eq!(address.port(), 443);
    }
}

#[tokio::test]
async fn a_name_of_this_machine_is_refused() {
    let resolver = PublicResolver(SystemResolver);

    let error = resolve(&resolver, "localhost").await;

    assert_eq!(error, Err("the name has no public address".to_owned()));
}

#[tokio::test]
async fn passes_on_a_failed_lookup() {
    let resolver = PublicResolver(FixedResolver::failing());

    let error = resolve(&resolver, "push.example").await;

    assert_eq!(error, Err("the lookup failed".to_owned()));
}
