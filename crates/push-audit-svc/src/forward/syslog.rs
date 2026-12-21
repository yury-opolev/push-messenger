//! The syslog sink: RFC 5424 messages over TLS (RFC 5425) with octet-counting frames, on one
//! connection that is opened again when the server closes it.
//!
//! The message is the archived line. A line over 64 KiB would break receivers that cap a
//! message, so it is replaced by a short stub that names the record.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use push_audit::decode_line;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::ForwardError;
use super::endpoint::Endpoint;
use super::queue::{Delivery, Transport};

/// Facility 13 (log audit) and severity 6 (informational): 13 * 8 + 6.
const PRIORITY: u8 = 110;
/// The longest message sent as it is.
const MAX_MESSAGE: usize = 64 * 1024;
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
const WRITE_LIMIT: Duration = Duration::from_secs(30);

type Connection = TlsStream<TcpStream>;

/// The sink that writes framed messages to a TLS syslog server.
pub struct Syslog {
    connector: TlsConnector,
    server_name: ServerName<'static>,
    address: String,
    host: String,
    hostname: String,
    connection: Mutex<Option<Connection>>,
}

impl Syslog {
    pub fn new(
        config: Arc<ClientConfig>,
        endpoint: &Endpoint,
        hostname: &str,
    ) -> Result<Syslog, ForwardError> {
        let server_name = ServerName::try_from(endpoint.host.clone())
            .map_err(|_| ForwardError::Endpoint("syslog"))?;
        Ok(Syslog {
            connector: TlsConnector::from(config),
            server_name,
            address: endpoint.address(),
            host: endpoint.host.clone(),
            hostname: hostname.to_string(),
            connection: Mutex::new(None),
        })
    }

    /// Whether the connection is open and the server has not closed it.
    #[cfg(test)]
    async fn is_connected(&self) -> bool {
        match self.connection.lock().await.as_mut() {
            Some(stream) => is_open(stream).await,
            None => false,
        }
    }

    async fn connect(&self) -> std::io::Result<Connection> {
        let connecting = async {
            let tcp = TcpStream::connect(&self.address).await?;
            self.connector.connect(self.server_name.clone(), tcp).await
        };
        timeout(CONNECT_LIMIT, connecting)
            .await
            .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
    }

    /// The open connection: the one held when the server has not closed it, else a new one.
    async fn open<'slot>(
        &self,
        slot: &'slot mut Option<Connection>,
    ) -> Option<&'slot mut Connection> {
        if let Some(stream) = slot.as_mut()
            && !is_open(stream).await
        {
            *slot = None;
        }
        if slot.is_none() {
            match self.connect().await {
                Ok(stream) => *slot = Some(stream),
                Err(error) => {
                    tracing::warn!(host = %self.host, error = %error, "a syslog sink cannot connect");
                    return None;
                }
            }
        }
        slot.as_mut()
    }
}

/// A closed connection reads as the end of the stream at once; an open one has nothing to read.
async fn is_open(stream: &mut Connection) -> bool {
    let mut byte = [0u8; 1];
    timeout(Duration::ZERO, stream.read(&mut byte))
        .await
        .is_err()
}

/// A header field of RFC 5424: printable ASCII without spaces and at most `limit` long, or `-`.
fn field(text: &str, limit: usize) -> &str {
    let valid =
        !text.is_empty() && text.len() <= limit && text.bytes().all(|b| b.is_ascii_graphic());
    if valid { text } else { "-" }
}

/// The message id and the message of a line: the line itself, or the stub of a long one.
fn summary(line: &str) -> (String, String) {
    let decoded = decode_line(line).ok();
    let kind = decoded
        .as_ref()
        .map(|chained| chained.record.body.kind().as_str());
    if line.len() <= MAX_MESSAGE {
        return (field(kind.unwrap_or("-"), 32).to_string(), line.to_string());
    }
    let stub = match &decoded {
        Some(chained) => json!({
            "id": chained.record.id,
            "kind": kind,
            "hash": chained.hash.to_string(),
            "truncated": true,
        }),
        None => json!({ "truncated": true }),
    };
    (field(kind.unwrap_or("-"), 32).to_string(), stub.to_string())
}

/// The octet-counting frame of `line`: its length, a space and the RFC 5424 message.
pub fn frame(line: &str, hostname: &str, now: DateTime<Utc>) -> Vec<u8> {
    let (message_id, message) = summary(line);
    let time = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let hostname = field(hostname, 255);
    let text = format!("<{PRIORITY}>1 {time} {hostname} push-audit - {message_id} - {message}");
    format!("{} {text}", text.len()).into_bytes()
}

#[async_trait]
impl Transport for Syslog {
    async fn deliver(&self, lines: &[Arc<str>]) -> Delivery {
        let now = Utc::now();
        let bytes: Vec<u8> = lines
            .iter()
            .flat_map(|line| frame(line, &self.hostname, now))
            .collect();
        let mut slot = self.connection.lock().await;
        let Some(stream) = self.open(&mut slot).await else {
            return Delivery::Retry;
        };
        let writing = async {
            stream.write_all(&bytes).await?;
            stream.flush().await
        };
        if matches!(timeout(WRITE_LIMIT, writing).await, Ok(Ok(()))) {
            return Delivery::Sent;
        }
        *slot = None;
        Delivery::Retry
    }
}

#[cfg(test)]
mod tests;
