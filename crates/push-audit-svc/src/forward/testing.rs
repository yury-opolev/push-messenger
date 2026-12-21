//! Test servers for the forwarding sinks: a TLS listener with a certificate for `localhost`
//! from a throwaway authority, and a minimal HTTPS server on top of it.

use std::sync::{Arc, Mutex};

use push_audit::record::trail::OptOutChanged;
use push_audit::record::{Actor, AuditRecord, Body, Day, Payload, Timestamp};
use push_audit::{ChainWriter, Hash, Segment};
use push_credentials::testing::TestCa;
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

/// Chained record lines of an opt-out record each, numbered from 1, as the archive writes them.
pub fn chained_lines(count: u64) -> Vec<String> {
    let day: Day = "2026-12-20".parse().unwrap();
    let at: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let mut writer = ChainWriter::new(Segment { day, shard: 0 }, Hash::ZERO);
    (1..=count)
        .map(|subject| {
            let record = AuditRecord {
                id: uuid::Uuid::from_u128(subject.into()),
                occurred_at: at,
                client_ts: None,
                actor: Actor::person(uuid::Uuid::from_u128(subject.into())),
                conversation_id: None,
                members_at_time: None,
                correlation: None,
                config_version: "0".repeat(64),
                policy_version: None,
                body: Body::Plain(Payload::OptOutChanged(OptOutChanged {
                    subject: uuid::Uuid::from_u128(subject.into()),
                    opted_out: true,
                })),
            };
            writer.append(record, at).unwrap().text
        })
        .collect()
}

/// A request the HTTPS server received.
#[derive(Clone, Debug)]
pub struct Request {
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        let found = self
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.as_str())
    }
}

/// A TLS listener on a free local port, trusted by `ca`.
pub struct TlsEndpoint {
    pub listener: TcpListener,
    pub ca: TestCa,
    acceptor: TlsAcceptor,
}

impl TlsEndpoint {
    pub async fn start() -> TlsEndpoint {
        let ca = TestCa::new();
        let (certificate, key) = ca.server_for(&["localhost", "127.0.0.1"]);
        let certificates = vec![CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap()];
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certificates, key)
            .unwrap();
        TlsEndpoint {
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            ca,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        }
    }

    pub fn port(&self) -> u16 {
        self.listener.local_addr().unwrap().port()
    }

    /// The endpoint text of a sink of this server, such as `https://localhost:4318/v1/logs`.
    pub fn url(&self, scheme: &str, path: &str) -> String {
        format!("{scheme}://localhost:{}{path}", self.port())
    }

    /// Accepts one connection and completes its handshake.
    pub async fn accept(&self) -> std::io::Result<TlsStream<TcpStream>> {
        let (stream, _) = self.listener.accept().await?;
        self.acceptor.accept(stream).await
    }
}

/// Answers each request with the status that `answer` gives, and keeps the requests.
pub fn serve_http(
    endpoint: Arc<TlsEndpoint>,
    answer: impl Fn(&Request) -> u16 + Send + Sync + 'static,
) -> Arc<Mutex<Vec<Request>>> {
    let received = Arc::new(Mutex::new(Vec::new()));
    let kept = received.clone();
    tokio::spawn(async move {
        loop {
            let Ok(mut stream) = endpoint.accept().await else {
                continue;
            };
            let Some(request) = read_request(&mut stream).await else {
                continue;
            };
            let status = answer(&request);
            kept.lock().unwrap().push(request);
            let reply =
                format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    received
}

async fn more(stream: &mut TlsStream<TcpStream>, buffer: &mut Vec<u8>) -> Option<()> {
    let mut chunk = [0u8; 4096];
    match stream.read(&mut chunk).await {
        Ok(0) | Err(_) => None,
        Ok(read) => {
            buffer.extend_from_slice(&chunk[..read]);
            Some(())
        }
    }
}

async fn read_request(stream: &mut TlsStream<TcpStream>) -> Option<Request> {
    let mut buffer = Vec::new();
    let end = loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        more(stream, &mut buffer).await?;
    };
    let head = String::from_utf8_lossy(&buffer[..end]).to_string();
    let headers: Vec<(String, String)> = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect();
    let length = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    while buffer.len() < end + length {
        more(stream, &mut buffer).await?;
    }
    Some(Request {
        headers,
        body: buffer[end..end + length].to_vec(),
    })
}
