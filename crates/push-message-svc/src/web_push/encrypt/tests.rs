//! The values come from RFC 8291, section 5 and appendix A, and RFC 8188, section 3.1.

use super::super::testing::{decode, decode_array};
use super::*;

const MESSAGE: &[u8] = b"When I grow up, I want to be a watermelon";
const SERVER_PUBLIC_KEY: &str = "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIg
    Dll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
const BROWSER_PUBLIC_KEY: &str = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-
    JvLexhqUzORcx aOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
const SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
const AUTH_SECRET: &str = "BTBZMqHH6r4Tts7J_aSIgg";
const SHARED_SECRET: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
const INPUT_KEYING_MATERIAL: &str = "S4lYMb_L0FxCeq0WhDx813KgSYqU26kOyzWUdsXYyrg";
const CONTENT_KEY: &str = "oIhVW04MRdy2XN9CiKLxTg";
const NONCE: &str = "4h_95klXJ5E_qnoN";
const BODY: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml
    mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT
    pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN";

fn subscriber() -> SubscriberKeys {
    SubscriberKeys::new(&decode(BROWSER_PUBLIC_KEY), &decode(AUTH_SECRET)).unwrap()
}

#[test]
fn combines_the_shared_and_the_authentication_secret_as_in_the_rfc() {
    let material = input_keying_material(
        &decode(SHARED_SECRET),
        &subscriber(),
        &decode_array(SERVER_PUBLIC_KEY),
    );

    assert_eq!(material.as_slice(), decode(INPUT_KEYING_MATERIAL));
}

#[test]
fn derives_the_content_key_and_the_nonce_of_the_rfc() {
    let keys = derive(
        &decode(SHARED_SECRET),
        &subscriber(),
        &decode_array(SERVER_PUBLIC_KEY),
        &decode_array(SALT),
    );

    assert_eq!(keys.content_key.as_slice(), decode(CONTENT_KEY));
    assert_eq!(keys.nonce.as_slice(), decode(NONCE));
}

#[test]
fn derives_the_content_key_and_the_nonce_of_the_content_coding_rfc() {
    let keys = content_keys(
        &decode("yqdlZ-tYemfogSmv7Ws5PQ"),
        &decode_array("I1BsxtFttlv3u_Oo94xnmw"),
    );

    assert_eq!(
        keys.content_key.as_slice(),
        decode("_wniytB-ofscZDh4tbSjHw")
    );
    assert_eq!(keys.nonce.as_slice(), decode("Bcs8gkIRKLI8GeI8"));
}

#[test]
fn encodes_the_body_of_the_rfc() {
    let keys = Keys {
        content_key: decode_array(CONTENT_KEY),
        nonce: decode_array(NONCE),
    };

    let body = encode(
        MESSAGE,
        MESSAGE.len(),
        &keys,
        &decode_array(SERVER_PUBLIC_KEY),
        &decode_array(SALT),
    )
    .unwrap();

    assert_eq!(body, decode(BODY));
}

#[test]
fn the_longest_message_is_the_one_the_rfc_names() {
    assert_eq!(RFC_MAX_MESSAGE_BYTES, 3993);
    assert_eq!(HEADER_BYTES, 86);
}

#[test]
fn refuses_a_public_key_of_the_wrong_size_or_form() {
    let auth_secret = [1; 16];
    let mut compressed = [7; 65];
    compressed[0] = 0x02;

    for public_key in [&[][..], &[4; 64], &[4; 66], &compressed] {
        assert_eq!(
            SubscriberKeys::new(public_key, &auth_secret),
            Err(InvalidKeys::PublicKey)
        );
    }
}

#[test]
fn refuses_an_authentication_secret_of_the_wrong_size() {
    for auth_secret in [&[][..], &[1; 15], &[1; 17]] {
        assert_eq!(
            SubscriberKeys::new(&[4; 65], auth_secret),
            Err(InvalidKeys::AuthSecret)
        );
    }
}

#[test]
fn does_not_seal_for_a_key_that_is_no_point_on_the_curve() {
    let subscriber = SubscriberKeys::new(&[4; 65], &[1; 16]).unwrap();

    assert_eq!(seal(MESSAGE, &subscriber), Err(SealError::Keys));
}

#[test]
fn does_not_seal_a_message_that_is_too_long() {
    let message = [0; MAX_MESSAGE_BYTES + 1];

    assert_eq!(seal(&message, &subscriber()), Err(SealError::TooLong));
}

#[test]
fn debug_shows_no_key() {
    assert_eq!(format!("{:?}", subscriber()), "SubscriberKeys(redacted)");
}
