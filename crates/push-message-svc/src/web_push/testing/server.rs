//! A push service on this machine, with TLS and a certificate for the name of a real one.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Certificate;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::ring::default_provider;

pub(crate) const HOST: &str = "fcm.googleapis.com";

/// What the server does with one request.
#[derive(Clone, Copy)]
pub(crate) enum Reply {
    /// Status line and headers, without the empty line at the end.
    Head(&'static str),
    /// An answer whose body never ends.
    Endless,
    /// The same as `Head`, after some time.
    Slow(Duration, &'static str),
    /// Reads the request and stays silent.
    Silence,
}

/// One request as it came in.
#[derive(Clone)]
pub(crate) struct Received {
    pub(crate) line: String,
    /// In lower case, in the order of the request.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Received {
    pub(crate) fn header(&self, name: &str) -> &str {
        let found = self.headers.iter().find(|(key, _)| key == name);
        &found.unwrap_or_else(|| panic!("no header {name}")).1
    }
}

pub(crate) struct PushServer {
    pub(crate) address: SocketAddr,
    pub(crate) certificate: Certificate,
    connections: Arc<Mutex<usize>>,
    received: Arc<Mutex<Vec<Received>>>,
}

impl PushServer {
    /// Starts a server that gives `replies` in order, one for each request.
    pub(crate) async fn start(replies: &[Reply]) -> Self {
        let replies = replies.to_vec();
        let replies = Mutex::new(replies.into_iter());
        Self::start_with(move |_| {
            let next = replies.lock().unwrap().next();
            next.expect("a reply for each request")
        })
        .await
    }

    /// Starts a server that asks `reply` what to do with a request.
    pub(crate) async fn start_with(
        reply: impl Fn(&Received) -> Reply + Send + Sync + 'static,
    ) -> Self {
        Self::start_as(HOST, reply).await
    }

    /// [`Self::start_with`], with a certificate for `name`.
    pub(crate) async fn start_as(
        name: &str,
        reply: impl Fn(&Received) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let made = rcgen::generate_simple_self_signed([name.to_owned()]).unwrap();
        let certificate = Certificate::from_der(made.cert.der()).unwrap();
        let key = made.key_pair.serialize_der().try_into().unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            address: listener.local_addr().unwrap(),
            certificate,
            connections: Arc::default(),
            received: Arc::default(),
        };
        let connections = Arc::clone(&server.connections);
        let received = Arc::clone(&server.received);
        let reply = Arc::new(reply);
        tokio::spawn(async move {
            let acceptor = TlsAcceptor::from(Arc::new(config));
            while let Ok((stream, _)) = listener.accept().await {
                *connections.lock().unwrap() += 1;
                tokio::spawn(answer(
                    acceptor.clone(),
                    stream,
                    Arc::clone(&reply),
                    Arc::clone(&received),
                ));
            }
        });
        server
    }

    pub(crate) fn connections(&self) -> usize {
        *self.connections.lock().unwrap()
    }

    pub(crate) fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }
}

/// Reads one request and answers it. Then the connection closes, so that each request is one
/// connection. A client that goes away early is no failure.
async fn answer(
    acceptor: TlsAcceptor,
    stream: TcpStream,
    reply: Arc<impl Fn(&Received) -> Reply>,
    received: Arc<Mutex<Vec<Received>>>,
) {
    let Ok(stream) = acceptor.accept(stream).await else {
        return;
    };
    let mut stream = BufReader::new(stream);
    let request = read_request(&mut stream).await;
    let reply = reply(&request);
    received.lock().unwrap().push(request);
    if let Reply::Slow(delay, _) = reply {
        tokio::time::sleep(delay).await;
    }
    let head = match reply {
        Reply::Head(head) | Reply::Slow(_, head) => {
            format!("{head}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        }
        Reply::Endless => "HTTP/1.1 201 Created\r\nConnection: close\r\n\r\n".to_owned(),
        Reply::Silence => return std::future::pending().await,
    };
    let _ = stream.write_all(head.as_bytes()).await;
    while matches!(reply, Reply::Endless) && stream.write_all(&[b'x'; 8192]).await.is_ok() {}
    let _ = stream.shutdown().await;
}

async fn read_request(stream: &mut (impl AsyncBufReadExt + Unpin)) -> Received {
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        if line.trim_end().is_empty() {
            break;
        }
        lines.push(line.trim_end().to_owned());
    }
    let mut request = Received {
        line: lines.remove(0),
        headers: lines.iter().map(|line| split_header(line)).collect(),
        body: Vec::new(),
    };
    let length = request.header("content-length").parse().unwrap();
    request.body.resize(length, 0);
    stream.read_exact(&mut request.body).await.unwrap();
    request
}

fn split_header(line: &str) -> (String, String) {
    let (name, value) = line.split_once(": ").unwrap();
    (name.to_lowercase(), value.to_owned())
}
