//! TLS for the forwarding sinks: the system roots, an optional extra bundle of authorities,
//! and nothing else. There is no way to turn verification off.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ClientConfig, RootCertStore};

use super::ForwardError;

/// How long one request may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The client settings: the native roots, and the certificates in `extra_ca` when it is set.
pub fn client_config(extra_ca: Option<&Path>) -> Result<Arc<ClientConfig>, ForwardError> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Some(path) = extra_ca {
        add_bundle(&mut roots, path)?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| ForwardError::Tls(error.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Adds every certificate of a PEM file. A file without one is an error.
fn add_bundle(roots: &mut RootCertStore, path: &Path) -> Result<(), ForwardError> {
    let certificates = CertificateDer::pem_file_iter(path)
        .map_err(|_| ForwardError::CaFile)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ForwardError::CaFile)?;
    if certificates.is_empty() {
        return Err(ForwardError::CaFile);
    }
    for certificate in certificates {
        roots.add(certificate).map_err(|_| ForwardError::CaFile)?;
    }
    Ok(())
}

/// A client that speaks HTTPS only, follows no redirect, and gives up after 30 seconds.
pub fn http_client(config: &ClientConfig) -> Result<reqwest::Client, ForwardError> {
    reqwest::Client::builder()
        .use_preconfigured_tls(config.clone())
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| ForwardError::Tls(error.without_url().to_string()))
}

#[cfg(test)]
mod tests;
