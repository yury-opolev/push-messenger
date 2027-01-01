//! The way in: the address of a client, and its request for a WebSocket.

use std::net::{IpAddr, SocketAddr};

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use push_proto::MAX_FRAME_BYTES;

use super::door::Place;
use super::{Admitted, App, close_with, connection, identify, verify};
use crate::connection_log::{ConnectionLog, EndReason, EndedBy};
use crate::session::Session;
use crate::socket::{ClientSocket, Close};
use crate::tokens::{Claims, TokenError};

/// A message is at most [`MAX_FRAME_BYTES`]. A WebSocket frame may be bigger, up to
/// 512 KiB, so that a message over the limit is read whole and refused with a close frame
/// (1009) the client can read; a frame above 512 KiB is refused from its header, before
/// its payload is buffered, and the client may only see the connection drop.
const MAX_WEBSOCKET_FRAME: usize = 4 * MAX_FRAME_BYTES;

/// Takes a WebSocket when there is a place for one more connection that has not signed in.
pub(super) async fn upgrade(
    upgrade: WebSocketUpgrade,
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ip = client_ip(&headers, app.config.client_ip_header.as_ref(), peer);
    let waiting = match app.door.enter(ip) {
        Ok(waiting) => waiting,
        Err(full) => return full.into_response(),
    };
    let sessions = app.sessions.clone();
    upgrade
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_WEBSOCKET_FRAME)
        .on_upgrade(move |socket| {
            let log = ConnectionLog::open(app.strangers.clone());
            let socket = ClientSocket::new(socket, log);
            sessions.track_future(connection(socket, app, ip, waiting))
        })
}

/// [`identify`], unless a newer connection takes the place first. Either way the place is free
/// again afterwards.
pub(super) async fn sign_in(
    socket: &mut ClientSocket,
    session: &mut Session,
    app: &App,
    (ip, place): (IpAddr, Place),
) -> Option<Admitted> {
    tokio::select! {
        biased;
        () = place.taken() => {
            // At once, without waiting for a goodbye: the place is somebody else's.
            socket.log.end(EndedBy::Server, EndReason::PLACE_TAKEN, None);
            None
        }
        admitted = identify(socket, session, app, (ip, &place)) => admitted,
    }
}

/// The claims of a token that came with `Identify`. The connection keeps its place while they
/// are checked and after they pass.
pub(super) async fn checked(app: &App, token: &str, place: &Place) -> Result<Claims, TokenError> {
    place.keep();
    let claims = verify(&app.verifier, token).await;
    if claims.is_err() {
        place.refused();
    }
    claims
}

/// Refuses a sign-in after [`checked`]: the place may go while the connection says goodbye.
pub(super) async fn refuse(socket: &mut ClientSocket, place: &Place, close: Close) {
    place.refused();
    close_with(socket, close).await;
}

/// The client's IP: the last entry of the last line of the configured header, which the
/// proxy in front overwrites or appends to (`X-Real-IP` on ingress-nginx); else the peer.
fn client_ip(
    headers: &HeaderMap,
    header: Option<&axum::http::HeaderName>,
    peer: SocketAddr,
) -> IpAddr {
    header
        .and_then(|name| headers.get_all(name).iter().next_back())
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit(',').next())
        .and_then(|last| last.trim().parse().ok())
        .unwrap_or(peer.ip())
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderName, HeaderValue};

    use super::*;

    const PEER: &str = "192.0.2.1:4000";

    fn peer() -> SocketAddr {
        PEER.parse().unwrap()
    }

    fn headers(name: &str, lines: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(line).unwrap(),
            );
        }
        headers
    }

    fn forwarded() -> HeaderName {
        HeaderName::from_static("x-forwarded-for")
    }

    #[test]
    fn the_last_entry_of_forwarded_for_is_used() {
        let headers = headers("x-forwarded-for", &["203.0.113.9, 198.51.100.7,  10.1.1.1"]);
        assert_eq!(
            client_ip(&headers, Some(&forwarded()), peer()),
            "10.1.1.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn the_last_line_wins_over_earlier_lines() {
        let headers = headers(
            "x-forwarded-for",
            &["203.0.113.9, 198.51.100.7", "10.1.1.1, 10.2.2.2"],
        );
        assert_eq!(
            client_ip(&headers, Some(&forwarded()), peer()),
            "10.2.2.2".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn an_invalid_value_falls_back_to_the_peer() {
        let headers = headers("x-forwarded-for", &["203.0.113.9, not-an-ip"]);
        assert_eq!(client_ip(&headers, Some(&forwarded()), peer()), peer().ip());
    }

    #[test]
    fn a_missing_header_or_no_configured_header_falls_back_to_the_peer() {
        assert_eq!(
            client_ip(&HeaderMap::new(), Some(&forwarded()), peer()),
            peer().ip()
        );
        let headers = headers("x-forwarded-for", &["10.1.1.1"]);
        assert_eq!(client_ip(&headers, None, peer()), peer().ip());
    }

    #[test]
    fn an_ipv6_address_is_accepted() {
        let headers = headers("x-forwarded-for", &["203.0.113.9, 2001:db8::1"]);
        assert_eq!(
            client_ip(&headers, Some(&forwarded()), peer()),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn x_real_ip_works_when_configured() {
        let headers = headers("x-real-ip", &["198.51.100.20"]);
        let name = HeaderName::from_static("x-real-ip");
        assert_eq!(
            client_ip(&headers, Some(&name), peer()),
            "198.51.100.20".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client_ip(&headers, Some(&forwarded()), peer()), peer().ip());
    }
}
