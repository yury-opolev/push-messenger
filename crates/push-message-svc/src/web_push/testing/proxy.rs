//! A forward proxy on this machine that leads every name to one address.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};

use crate::web_push::proxy::ProxyAddress;

/// What the proxy does with a request.
#[derive(Clone, Copy)]
pub(crate) enum Way {
    /// Connects to this address, whatever name was asked for.
    To(SocketAddr),
    /// Answers with this status line.
    Refused(&'static str),
    Silence,
}

pub(crate) struct FakeProxy {
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
}

impl FakeProxy {
    pub(crate) async fn start(way: Way) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Self {
            port: listener.local_addr().unwrap().port(),
            asked: Arc::default(),
        };
        let asked = Arc::clone(&proxy.asked);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(serve(client, way, Arc::clone(&asked)));
            }
        });
        proxy
    }

    /// The address of the proxy, with `host` as the name of this machine.
    pub(crate) fn at(&self, host: &str) -> ProxyAddress {
        ProxyAddress::parse(&format!("http://{host}:{}", self.port)).unwrap()
    }

    /// The head of each request.
    pub(crate) fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

/// A client that goes away early is no failure.
async fn serve(mut client: TcpStream, way: Way, asked: Arc<Mutex<Vec<String>>>) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let Ok(byte) = client.read_u8().await else {
            return;
        };
        head.push(byte);
    }
    asked.lock().unwrap().push(String::from_utf8(head).unwrap());
    match way {
        Way::To(address) => {
            let mut server = TcpStream::connect(address).await.unwrap();
            let _ = client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
            let _ = copy_bidirectional(&mut client, &mut server).await;
        }
        Way::Refused(status) => {
            let head = format!("{status}\r\nContent-Length: 0\r\n\r\n");
            let _ = client.write_all(head.as_bytes()).await;
        }
        Way::Silence => std::future::pending().await,
    }
}
