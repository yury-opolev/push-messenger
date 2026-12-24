use super::*;

fn assert_public(expected: bool, addresses: &[&str]) {
    for address in addresses {
        let parsed: IpAddr = address.parse().unwrap();
        assert_eq!(is_public(parsed), expected, "{address}");
    }
}

#[test]
fn takes_public_addresses() {
    assert_public(
        true,
        &[
            "1.1.1.1",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "142.250.74.10",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "223.255.255.255",
            "2001:200::1",
            "2606:4700::1111",
            "2a00:1450:400f:80d::200a",
        ],
    );
}

#[test]
fn refuses_private_and_local_ipv4_addresses() {
    assert_public(
        false,
        &[
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.255",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
        ],
    );
}

#[test]
fn refuses_ipv4_addresses_with_a_special_purpose() {
    assert_public(
        false,
        &[
            "0.0.0.0",
            "0.1.2.3",
            "168.63.129.16",
            "192.0.0.8",
            "192.0.2.1",
            "192.31.196.1",
            "192.52.193.1",
            "192.175.48.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
        ],
    );
}

#[test]
fn refuses_ipv6_addresses_that_are_not_public_unicast() {
    assert_public(
        false,
        &[
            "::",
            "::1",
            "100::1",
            "2001::1",
            "2001:2::1",
            "2001:20::1",
            "2001:db8::1",
            "2620:4f:8000::1",
            "3fff::1",
            "5f00::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ],
    );
}

#[test]
fn refuses_ipv4_addresses_inside_ipv6_addresses() {
    assert_public(
        false,
        &[
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:1.1.1.1",
            "::127.0.0.1",
            "2002:7f00:1::",
            "2002:a00:1::",
            "64:ff9b:1::a00:1",
        ],
    );
}

#[test]
fn judges_a_nat64_address_by_the_ipv4_address_in_it() {
    assert_public(true, &["64:ff9b::1.1.1.1"]);
    assert_public(
        false,
        &[
            "64:ff9b::10.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::169.254.169.254",
        ],
    );
}
