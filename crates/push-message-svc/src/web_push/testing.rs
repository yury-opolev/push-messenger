//! What the tests of this module share.

pub(crate) mod browser;
pub(crate) mod database;
pub(crate) mod gate;
pub(crate) mod proxy;
pub(crate) mod server;
pub(crate) mod world;

use std::net::SocketAddr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};

use super::vapid::Vapid;

/// The bytes of a base64url value as the RFCs print it, with spaces and line breaks.
pub(super) fn decode(printed: &str) -> Vec<u8> {
    let text: String = printed.split_whitespace().collect();
    URL_SAFE_NO_PAD.decode(text).unwrap()
}

/// [`decode`] for a value whose length is fixed.
pub(super) fn decode_array<const LENGTH: usize>(printed: &str) -> [u8; LENGTH] {
    decode(printed).try_into().unwrap()
}

/// An identity with a new key.
pub(crate) fn vapid() -> Vapid {
    let random = SystemRandom::new();
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
    Vapid::new(key.as_ref(), "https://example.com").unwrap()
}

/// A resolver that gives the same answer for every name.
pub(super) struct FixedResolver(Result<Vec<SocketAddr>, &'static str>);

impl FixedResolver {
    pub(super) fn new(addresses: &[&str]) -> Self {
        let addresses = addresses.iter().map(|address| address.parse().unwrap());
        Self(Ok(addresses.collect()))
    }

    pub(super) fn failing() -> Self {
        Self(Err("the lookup failed"))
    }
}

impl Resolve for FixedResolver {
    fn resolve(&self, _: Name) -> Resolving {
        let answer = self.0.clone();
        Box::pin(async move { Ok(Box::new(answer?.into_iter()) as Addrs) })
    }
}
