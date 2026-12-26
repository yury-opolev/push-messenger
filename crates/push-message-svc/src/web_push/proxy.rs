//! The egress proxy that all pushes can go through, and the name lookup of a client that uses it.
//!
//! The proxy is asked with CONNECT for the name of a push service. TLS then runs from this server
//! to the push service, so the proxy sees the name, the time and the size, and nothing else.
//!
//! This server no longer looks up the name of the push service. So it is the proxy that must refuse
//! private addresses.

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::net::lookup_host;

const SCHEME: &str = "http://";

/// The address of a proxy is not of the one form that is taken. It does not repeat the address,
/// which could hold a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "expected http://, a host and a port, such as http://proxy.example.internal:4750, without a \
     path, a query, a user name or a password"
)]
pub struct InvalidProxy;

/// Where the proxy is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyAddress {
    url: String,
    host: String,
    port: u16,
}

impl ProxyAddress {
    /// Reads `http://host:port`. Nothing may follow, not even a slash.
    pub fn parse(address: &str) -> Result<Self, InvalidProxy> {
        let place = address.strip_prefix(SCHEME).ok_or(InvalidProxy)?;
        let (host, port) = place.rsplit_once(':').ok_or(InvalidProxy)?;
        let host = host.to_ascii_lowercase();
        if !is_host(&host) {
            return Err(InvalidProxy);
        }
        Ok(Self {
            url: format!("{SCHEME}{host}:{port}"),
            host,
            port: port_of(port).ok_or(InvalidProxy)?,
        })
    }

    pub(super) fn as_str(&self) -> &str {
        &self.url
    }
}

/// Whether `host` is a name or an IP address in its normal form.
fn is_host(host: &str) -> bool {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b".-[]:".contains(&byte);
    let url = Url::parse(&format!("{SCHEME}{host}"));
    host.bytes().all(is_plain) && url.is_ok_and(|url| url.host_str() == Some(host))
}

/// The port, written without a sign and without zeros in front.
fn port_of(text: &str) -> Option<u16> {
    let port: u16 = text.parse().ok()?;
    (port != 0 && port.to_string() == text).then_some(port)
}

/// The client asked for another name than the proxy's.
#[derive(Debug, thiserror::Error)]
#[error("only the name of the proxy is looked up")]
struct NotTheProxy;

/// Looks up the proxy and nothing else. If the client ever tried to reach a push service directly,
/// it would find no address.
pub(super) struct ProxyResolver(pub(super) ProxyAddress);

impl Resolve for ProxyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let ProxyAddress { host, port, .. } = self.0.clone();
        Box::pin(async move {
            if name.as_str() != host {
                return Err(NotTheProxy.into());
            }
            // With its port: the client drops port 80 from the URL and then takes the one from here.
            let addresses: Vec<_> = lookup_host((host, port)).await?.collect();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests;
