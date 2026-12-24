//! The name lookup of the push client. The addresses it gives back are the ones that are
//! connected to, so a name cannot change its meaning between the check and the connection.

use std::net::SocketAddr;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::net::lookup_host;

use super::address::is_public;

const HTTPS_PORT: u16 = 443;

/// The name has no address that a push service can have.
#[derive(Debug, thiserror::Error)]
#[error("the name has no public address")]
struct NoPublicAddress;

/// Drops every address that is not public. Fails when none is left.
pub(super) struct PublicResolver<Inner>(pub(super) Inner);

impl<Inner: Resolve> Resolve for PublicResolver<Inner> {
    fn resolve(&self, name: Name) -> Resolving {
        let lookup = self.0.resolve(name);
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = lookup
                .await?
                .filter(|address| is_public(address.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(NoPublicAddress.into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Asks the operating system.
pub(super) struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<SocketAddr> =
                lookup_host((name.as_str(), HTTPS_PORT)).await?.collect();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests;
