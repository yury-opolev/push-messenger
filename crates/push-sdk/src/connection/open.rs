//! Opens the gateway's WebSocket.
//!
//! The TLS settings use the provider that the app installed as the process's default, as
//! reqwest does, else ring. They do not leave the choice to rustls: it panics when there is
//! no default and the build has both ring and aws-lc-rs, as a build of the whole workspace
//! does. A library must not set that default for the app that embeds it.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, RootCertStore};
use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{Connector, connect_async_tls_with_config};

use super::{Endpoint, Socket};

/// Connects to the gateway, trusting the webpki roots. `ws://` uses no TLS.
pub(super) async fn open(endpoint: &Endpoint) -> Result<Socket, Error> {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    open_trusting(endpoint, roots).await
}

async fn open_trusting(endpoint: &Endpoint, roots: RootCertStore) -> Result<Socket, Error> {
    let mut request = endpoint.socket_url.as_str().into_client_request()?;
    if let Some(host) = &endpoint.host {
        let value = HeaderValue::from_str(host).map_err(|error| Error::HttpFormat(error.into()))?;
        request.headers_mut().insert("Host", value);
    }
    let tls = Connector::Rustls(Arc::new(client_config(
        CryptoProvider::get_default().cloned(),
        roots,
    )?));
    let (socket, _) = connect_async_tls_with_config(request, None, false, Some(tls)).await?;
    Ok(socket)
}

/// rustls's usual protocol versions and certificate checks, with no client certificate.
fn client_config(
    installed: Option<Arc<CryptoProvider>>,
    roots: RootCertStore,
) -> Result<ClientConfig, Error> {
    let provider = installed.unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| Error::Tls(error.into()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

#[cfg(test)]
mod tests {
    use rustls::ServerConfig;
    use rustls::crypto::{aws_lc_rs, ring};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use tokio_tungstenite::{MaybeTlsStream, accept_async};

    use super::*;

    /// A TLS listener on this machine that answers one WebSocket handshake, with a
    /// certificate for `name` that no root signed.
    async fn listener_for(name: &str) -> (Endpoint, RootCertStore) {
        let issued = rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(issued.key_pair.serialize_der()));
        let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![issued.cert.der().clone()], key)
            .unwrap();
        let mut its_own_root = RootCertStore::empty();
        its_own_root.add(issued.cert.der().clone()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            // A client that refuses the certificate ends the handshake here.
            if let Ok(stream) = acceptor.accept(stream).await {
                let _ = accept_async(stream).await;
            }
        });
        let endpoint = Endpoint {
            socket_url: format!("wss://localhost:{port}/v1/socket"),
            host: None,
        };
        (endpoint, its_own_root)
    }

    /// The state of a build of the whole workspace: rustls has two providers and the
    /// process has no default, so rustls cannot pick one by itself.
    #[tokio::test]
    async fn an_untrusted_certificate_is_a_tls_error_with_two_providers_and_no_default() {
        // Both lines compile only when both providers are in the build.
        let providers = [ring::default_provider(), aws_lc_rs::default_provider()];
        assert_eq!(providers.len(), 2);
        let (endpoint, _) = listener_for("localhost").await;

        let error = open(&endpoint).await.expect_err("no connection");

        assert!(
            format!("{error:?}").contains("InvalidCertificate(UnknownIssuer)"),
            "{error:?}"
        );
        assert!(CryptoProvider::get_default().is_none());
    }

    #[tokio::test]
    async fn a_trusted_certificate_connects_over_wss() {
        let (endpoint, roots) = listener_for("localhost").await;

        let socket = open_trusting(&endpoint, roots).await.expect("a connection");

        assert!(matches!(socket.get_ref(), MaybeTlsStream::Rustls(_)));
    }

    #[tokio::test]
    async fn a_certificate_for_another_name_is_refused() {
        let (endpoint, roots) = listener_for("push.example").await;

        let error = open_trusting(&endpoint, roots).await.expect_err("refused");

        assert!(
            format!("{error:?}").contains("NotValidForName"),
            "{error:?}"
        );
    }

    /// A provider an app could install: unlike ring's, it has one cipher suite.
    fn of_the_app() -> Arc<CryptoProvider> {
        let mut provider = aws_lc_rs::default_provider();
        provider.cipher_suites.truncate(1);
        Arc::new(provider)
    }

    // A process default stays for every test of the process, so these two pass it in.

    #[test]
    fn the_provider_the_app_installed_is_used() {
        let installed = of_the_app();

        let config = client_config(Some(installed.clone()), RootCertStore::empty()).unwrap();

        assert!(Arc::ptr_eq(config.crypto_provider(), &installed));
    }

    #[test]
    fn ring_is_used_when_the_app_installed_no_provider() {
        let config = client_config(None, RootCertStore::empty()).unwrap();

        let used = format!("{:?}", config.crypto_provider());
        assert_eq!(used, format!("{:?}", ring::default_provider()));
    }
}
