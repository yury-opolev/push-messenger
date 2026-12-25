//! The gateway's WebSocket as push-load holds it: one TCP connection per device (to the
//! target, or `--connect-to` on its port), Identify with the access token, then frames.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use push_proto::v1::frame::Body;
use push_proto::v1::{self, Capability, Identify, request, response};
use push_proto::{decode_frame, encode_frame, id};
use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config};
use uuid::Uuid;

use crate::config::Target;

pub type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// No close frame: the connection dropped (RFC 6455's 1006).
pub const ABNORMAL_CLOSE: u16 = 1006;
/// A close frame without a code (RFC 6455's 1005).
pub const NO_STATUS: u16 = 1005;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ready {
    pub user: Uuid,
    pub heartbeat: Duration,
    /// `Ready.capabilities` lists `CAPABILITY_CALLS`.
    pub calls: bool,
}

/// What became of an Identify.
pub enum Opened {
    Ready(Box<Socket>, Ready),
    /// The gateway closed the connection with this code before Ready.
    Closed(u16),
}

pub fn close_code(frame: Option<tokio_tungstenite::tungstenite::protocol::CloseFrame>) -> u16 {
    frame.map_or(NO_STATUS, |frame| frame.code.into())
}

/// TLS for `wss://` as push-sdk sets it (its connection/open.rs): the installed default
/// provider, else ring by name, and the webpki roots.
fn client_config(installed: Option<Arc<CryptoProvider>>) -> anyhow::Result<ClientConfig> {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = installed.unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("the TLS protocol versions")?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

async fn connect(target: &Target) -> anyhow::Result<Socket> {
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target.dial_address()))
        .await
        .map_err(|_| anyhow::anyhow!("the TCP connection timed out"))?
        .context("the TCP connection failed")?;
    stream.set_nodelay(true).context("set TCP_NODELAY")?;
    let request = target
        .socket_url()
        .into_client_request()
        .context("the socket URL")?;
    let tls = client_config(CryptoProvider::get_default().cloned())?;
    let handshake = client_async_tls_with_config(
        request,
        stream,
        None,
        Some(Connector::Rustls(Arc::new(tls))),
    );
    let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, handshake)
        .await
        .map_err(|_| anyhow::anyhow!("the WebSocket handshake timed out"))?
        .context("the WebSocket handshake failed")?;
    Ok(socket)
}

/// Connects and identifies with `access_token`, advertising `capabilities`.
pub async fn open(
    target: &Target,
    access_token: &str,
    capabilities: &[Capability],
) -> anyhow::Result<Opened> {
    let mut socket = connect(target).await?;
    let identify = Body::Identify(Identify {
        token: access_token.to_owned(),
        capabilities: capabilities.iter().copied().map(i32::from).collect(),
        ..Identify::default()
    });
    send(&mut socket, identify).await?;
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        let message = tokio::time::timeout_at(deadline, socket.next())
            .await
            .map_err(|_| anyhow::anyhow!("no answer to Identify within {ANSWER_TIMEOUT:?}"))?;
        match message {
            Some(Ok(Message::Binary(bytes))) => {
                match decode_frame(&bytes).context("decode a frame")? {
                    Body::Ready(ready) => {
                        if ready.heartbeat_ms == 0 {
                            bail!("Ready announced no heartbeat");
                        }
                        let user = id(&ready.user_id)
                            .map_err(|_| anyhow::anyhow!("Ready names no valid user"))?;
                        let heartbeat = Duration::from_millis(u64::from(ready.heartbeat_ms));
                        let calls = ready.capabilities.contains(&i32::from(Capability::Calls));
                        return Ok(Opened::Ready(
                            Box::new(socket),
                            Ready {
                                user,
                                heartbeat,
                                calls,
                            },
                        ));
                    }
                    _ => bail!("the gateway answered Identify with another frame"),
                }
            }
            Some(Ok(Message::Close(frame))) => return Ok(Opened::Closed(close_code(frame))),
            Some(Ok(_)) => {}
            Some(Err(_)) | None => return Ok(Opened::Closed(ABNORMAL_CLOSE)),
        }
    }
}

pub async fn send(socket: &mut Socket, body: Body) -> anyhow::Result<()> {
    tokio::time::timeout(
        WRITE_TIMEOUT,
        socket.send(Message::Binary(encode_frame(body).into())),
    )
    .await
    .map_err(|_| anyhow::anyhow!("sending a frame timed out"))?
    .context("sending a frame failed")
}

pub async fn close(mut socket: Socket) {
    let _ = tokio::time::timeout(Duration::from_secs(2), socket.close(None)).await;
}

/// Sends a request and waits for its answer, ignoring other frames: for preparation,
/// never for the measured run.
pub async fn ask(
    socket: &mut Socket,
    request_id: u64,
    body: request::Body,
) -> anyhow::Result<Result<response::Body, v1::Error>> {
    let request = v1::Request {
        request_id,
        body: Some(body),
    };
    send(socket, Body::Request(request)).await?;
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        let message = tokio::time::timeout_at(deadline, socket.next())
            .await
            .map_err(|_| anyhow::anyhow!("no answer to a request within {ANSWER_TIMEOUT:?}"))?;
        match message {
            Some(Ok(Message::Binary(bytes))) => {
                match decode_frame(&bytes).context("decode a frame")? {
                    Body::Response(answer) if answer.request_id == request_id => {
                        return Ok(Ok(answer.body.context("an empty answer")?));
                    }
                    Body::Error(error) if error.request_id == Some(request_id) => {
                        return Ok(Err(error));
                    }
                    _ => {}
                }
            }
            Some(Ok(Message::Close(frame))) => {
                bail!(
                    "the gateway closed the connection with {}",
                    close_code(frame)
                );
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => bail!("the connection dropped"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustls::ServerConfig;
    use rustls::crypto::{aws_lc_rs, ring};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;

    /// A TLS listener on this machine with a certificate that no root signed.
    async fn untrusted_target() -> Target {
        let issued = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(issued.key_pair.serialize_der()));
        let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![issued.cert.der().clone()], key)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let authority = format!("localhost:{}", listener.local_addr().unwrap().port());
        let acceptor = TlsAcceptor::from(Arc::new(config));
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            // The client refuses the certificate, so the handshake fails here too.
            let _ = acceptor.accept(stream).await;
        });
        let target = format!("https://{authority}");
        Target::new(&target, &authority, Some("127.0.0.1")).unwrap()
    }

    /// The state of a build of the whole workspace: rustls has two providers and the
    /// process has no default, so rustls cannot pick one by itself.
    #[tokio::test]
    async fn an_untrusted_certificate_is_a_tls_error_with_two_providers_and_no_default() {
        // Both lines compile only when both providers are in the build.
        let providers = [ring::default_provider(), aws_lc_rs::default_provider()];
        assert_eq!(providers.len(), 2);
        let target = untrusted_target().await;

        let error = connect(&target).await.expect_err("no connection");

        assert!(format!("{error:?}").contains("UnknownIssuer"), "{error:?}");
        assert!(CryptoProvider::get_default().is_none());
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

        let config = client_config(Some(installed.clone())).unwrap();

        assert!(Arc::ptr_eq(config.crypto_provider(), &installed));
    }

    #[test]
    fn ring_is_used_when_the_app_installed_no_provider() {
        let config = client_config(None).unwrap();

        let used = format!("{:?}", config.crypto_provider());
        assert_eq!(used, format!("{:?}", ring::default_provider()));
    }
}
