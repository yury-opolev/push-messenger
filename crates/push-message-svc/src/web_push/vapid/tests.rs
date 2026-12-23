use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use serde_json::Value;

use super::super::testing::decode;
use super::*;

const AUDIENCE: &str = "https://push.example.net";
const SUBJECT: &str = "mailto:push@example.com";

/// The header of RFC 8292, section 2.4.
const RFC_AUTHORIZATION: &str = concat!(
    "vapid t=eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.eyJhdWQiOiJodHRwczovL3",
    "B1c2guZXhhbXBsZS5uZXQiLCJleHAiOjE0NTM1MjM3NjgsInN1YiI6Im1ha",
    "Wx0bzpwdXNoQGV4YW1wbGUuY29tIn0.i3CYb7t4xfxCDquptFOepC9GAu_H",
    "LGkMlMuCGSK2rpiUfnK9ojFwDXb1JrErtmysazNjjvW2L9OkSSHzvoD1oA, ",
    "k=BA1Hxzyi1RUM1b5wjxsn7nGxAszw2u61m164i3MrAIxHF6YK5h4SDYic-dR",
    "uU_RCPCfA5aq9ojSwk5Y2EmClBPs",
);

fn private_key() -> Vec<u8> {
    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .unwrap()
        .as_ref()
        .to_vec()
}

fn vapid() -> Vapid {
    Vapid::new(&private_key(), SUBJECT).unwrap()
}

/// Reads a header as a push service does: checks the signature with the key in the header and
/// gives back the token's header, its claims and the key.
fn read(authorization: &str) -> (Value, Value, String) {
    let parameters = authorization.strip_prefix("vapid t=").unwrap();
    let (token, public_key) = parameters.split_once(", k=").unwrap();
    let (signed, signature) = token.rsplit_once('.').unwrap();
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, decode(public_key))
        .verify(signed.as_bytes(), &decode(signature))
        .expect("the signature is valid");
    let (header, claims) = signed.split_once('.').unwrap();
    let json = |part| serde_json::from_slice(&decode(part)).unwrap();
    (json(header), json(claims), public_key.to_owned())
}

#[test]
fn the_test_reader_takes_the_header_of_the_rfc() {
    let (header, claims, _) = read(RFC_AUTHORIZATION);

    assert_eq!(header, json!({"typ": "JWT", "alg": "ES256"}));
    assert_eq!(
        claims,
        json!({"aud": AUDIENCE, "exp": 1_453_523_768, "sub": SUBJECT})
    );
}

#[test]
fn signs_a_token_for_the_audience() {
    let vapid = vapid();
    let now = DateTime::from_timestamp(1_453_480_568, 0).unwrap();

    let (header, claims, public_key) = read(&vapid.authorization(AUDIENCE, now).unwrap());

    assert_eq!(header, json!({"typ": "JWT", "alg": "ES256"}));
    assert_eq!(
        claims,
        json!({"aud": AUDIENCE, "exp": 1_453_523_768, "sub": SUBJECT})
    );
    assert_eq!(public_key, vapid.public_key());
}

#[test]
fn a_token_is_good_for_no_more_than_a_day() {
    let now = Utc::now();

    let (_, claims, _) = read(&vapid().authorization(AUDIENCE, now).unwrap());

    let lifetime = claims["exp"].as_i64().unwrap() - now.timestamp();
    assert!(lifetime > 0);
    assert!(lifetime <= TimeDelta::hours(24).num_seconds());
}

#[test]
fn the_public_key_is_an_uncompressed_point() {
    let public_key = decode(vapid().public_key());

    assert_eq!(public_key.len(), 65);
    assert_eq!(public_key[0], 0x04);
}

#[test]
fn the_public_key_stays_the_same_for_one_private_key() {
    let private_key = private_key();

    let first = Vapid::new(&private_key, SUBJECT).unwrap();
    let second = Vapid::new(&private_key, "https://example.com/contact").unwrap();

    assert_eq!(first.public_key(), second.public_key());
}

#[test]
fn refuses_what_is_not_a_private_key() {
    assert_eq!(
        Vapid::new(b"no key", SUBJECT).unwrap_err(),
        InvalidVapid::Key
    );
}

#[test]
fn refuses_a_contact_that_no_push_service_can_use() {
    let private_key = private_key();
    let too_long = format!("mailto:{}@example.com", "a".repeat(256));

    for subject in [
        "",
        "push@example.com",
        "mailto:",
        "https://",
        "http://example.com",
        "mailto: push@example.com",
        "mailto:push@example.com\n",
        "mailto:p\u{fc}sh@example.com",
        &too_long,
    ] {
        let refused = Vapid::new(&private_key, subject).unwrap_err();
        assert_eq!(refused, InvalidVapid::Subject, "{subject}");
    }
}

#[test]
fn debug_shows_no_key() {
    assert_eq!(format!("{:?}", vapid()), "Vapid(redacted)");
}
