//! The local port that the browser brings the code to. It serves one address, on this computer
//! only, and it ends with the first good answer.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The longest request that is read: a browser's headers fit.
const MOST_BYTES: usize = 16 * 1024;
/// How long one connection may take to send its request.
const REQUEST_TIME: Duration = Duration::from_secs(5);

const DONE: &str = "This computer is connected. You can close this page.";
const REFUSED: &str = "This answer does not belong to the program that waits. Nothing was done.";
const UNKNOWN: &str = "There is nothing here.";

/// A listener on `127.0.0.1` that waits for the code.
pub(super) struct Callback {
    listener: TcpListener,
    port: u16,
    state: String,
}

/// What a request was.
#[derive(Debug, PartialEq, Eq)]
enum Visit {
    Code(String),
    WrongState,
    Other,
}

impl Callback {
    pub(super) async fn listen(state: &str) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        Ok(Self {
            listener,
            port,
            state: state.to_owned(),
        })
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }

    /// Waits for the code, and then closes the port. Every other request is answered and
    /// changes nothing.
    pub(super) async fn code(self) -> String {
        loop {
            let Ok((mut stream, _)) = self.listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let read = tokio::time::timeout(REQUEST_TIME, request_head(&mut stream)).await;
            let Ok(Ok(head)) = read else { continue };
            let visit = self.visit(&head);
            let (status, text) = match &visit {
                Visit::Code(_) => ("200 OK", DONE),
                Visit::WrongState => ("400 Bad Request", REFUSED),
                Visit::Other => ("404 Not Found", UNKNOWN),
            };
            let answered = answer(&mut stream, status, text);
            let _ = tokio::time::timeout(REQUEST_TIME, answered).await;
            if let Visit::Code(code) = visit {
                return code;
            }
        }
    }

    fn visit(&self, head: &str) -> Visit {
        let mut lines = head.lines();
        let mut words = lines.next().unwrap_or_default().split(' ');
        let (method, target) = (words.next(), words.next().unwrap_or_default());
        // Another name for this address is a page of somebody else that points here.
        let is_ours = lines.any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("host")
                    && value.trim() == format!("127.0.0.1:{}", self.port)
            })
        });
        let Some(query) = target.strip_prefix("/callback?") else {
            return Visit::Other;
        };
        if method != Some("GET") || !is_ours {
            return Visit::Other;
        }
        let field = |wanted: &str| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(name, _)| name == wanted)
                .map(|(_, value)| value.into_owned())
        };
        match (field("state"), field("code")) {
            (Some(state), Some(code)) if state == self.state && !code.is_empty() => {
                Visit::Code(code)
            }
            _ => Visit::WrongState,
        }
    }
}

/// The request line and the headers.
async fn request_head(stream: &mut TcpStream) -> io::Result<String> {
    let mut read = Vec::new();
    let mut part = [0u8; 1024];
    while !read.windows(4).any(|end| end == b"\r\n\r\n") {
        let count = stream.read(&mut part).await?;
        if count == 0 || read.len() + count > MOST_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        read.extend_from_slice(&part[..count]);
    }
    String::from_utf8(read).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// A small page without scripts. The address of this request holds the code, so nothing keeps
/// it or passes it on.
async fn answer(stream: &mut TcpStream, status: &str, text: &str) -> io::Result<()> {
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>push-messenger</title><p>{text}</p></html>"
    );
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'\r\nConnection: close\r\n\r\n",
        page.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(page.as_bytes()).await?;
    stream.shutdown().await
}
