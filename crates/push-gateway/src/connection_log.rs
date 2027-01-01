//! What the log says about one socket: "device connected", and exactly one "connection
//! ended", whichever way it ends (docs/connection-logs.md).
//!
//! The lines hold ids, fixed names and counts. Never text from the client: no message, name,
//! token, close reason or unreadable frame, and no IP address.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use push_proto::v1::frame::Body;
use tokio::time::Instant;
use tracing::field::{DisplayValue, display};
use uuid::Uuid;

/// Why a connection ended. Only the names below exist, so no free text gets into the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EndReason(&'static str);

impl EndReason {
    pub const CLIENT_CLOSED: Self = Self("client_closed");
    pub const LOST: Self = Self("lost");
    /// The gateway dropped the connection without an ending: a fault of its own.
    pub const ABORTED: Self = Self("aborted");
    pub const IDENTIFY_TIMEOUT: Self = Self("identify_timeout");
    /// A newer connection took the place of one that had not signed in.
    pub const PLACE_TAKEN: Self = Self("place_taken");
    pub const NOT_IDENTIFY: Self = Self("not_identify");
    pub const BAD_TOKEN: Self = Self("bad_token");
    pub const TOKEN_EXPIRED: Self = Self("token_expired");
    pub const TOKEN_KEYS_UNAVAILABLE: Self = Self("token_keys_unavailable");
    pub const TOO_MANY_CONNECTIONS: Self = Self("too_many_connections");
    pub const REFUSED_BY_MESSAGING: Self = Self("refused_by_messaging");
    pub const MESSAGING_UNAVAILABLE: Self = Self("messaging_unavailable");
    pub const TOO_MANY_FRAMES: Self = Self("too_many_frames");
    pub const IDLE: Self = Self("idle");
    pub const FRAME_TOO_BIG: Self = Self("frame_too_big");
    pub const WRITE_FAILED: Self = Self("write_failed");
    pub const DEVICE_REVOKED: Self = Self("device_revoked");
    pub const PASSWORD_RESET: Self = Self("password_reset");
    pub const TAKEN_OVER: Self = Self("taken_over");
    pub const SESSION_IN_USE: Self = Self("session_in_use");
    pub const SHUTTING_DOWN: Self = Self("shutting_down");
    pub const PROTOCOL_ERROR: Self = Self("protocol_error");
}

/// Who ended a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndedBy {
    Server,
    Client,
    /// Nobody said goodbye.
    Lost,
}

impl EndedBy {
    fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
            Self::Lost => "lost",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// No `Identify` yet.
    Opened,
    Identifying,
    Ready,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Identifying => "identifying",
            Self::Ready => "ready",
        }
    }
}

/// The visit id of `Identify`, which nobody checks: for the log only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visit {
    None,
    Known(Uuid),
    /// It was not 16 bytes.
    Unusable,
}

impl Visit {
    fn of(session_id: Option<&[u8]>) -> Self {
        match session_id.map(Uuid::from_slice) {
            None => Self::None,
            Some(Ok(id)) => Self::Known(id),
            Some(Err(_)) => Self::Unusable,
        }
    }

    fn id(self) -> Option<Uuid> {
        match self {
            Self::Known(id) => Some(id),
            Self::None | Self::Unusable => None,
        }
    }

    /// `false` when the client sent something else; not logged otherwise.
    fn usable(self) -> Option<bool> {
        (self == Self::Unusable).then_some(false)
    }
}

/// The received frames by kind.
#[derive(Debug, Default)]
struct FrameCounts(BTreeMap<&'static str, u32>);

impl FrameCounts {
    fn add(&mut self, kind: &'static str) {
        let count = self.0.entry(kind).or_default();
        *count = count.saturating_add(1);
    }

    fn total(&self) -> u32 {
        self.0.values().fold(0, |sum, n| sum.saturating_add(*n))
    }

    /// "ack=101 request=4 ping=1": the most frequent first.
    fn by_kind(&self) -> String {
        let mut kinds: Vec<_> = self.0.iter().collect();
        kinds.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        let words: Vec<_> = kinds
            .iter()
            .map(|(kind, count)| format!("{kind}={count}"))
            .collect();
        words.join(" ")
    }
}

/// Frames that cannot be decoded, and frames that only the server sends.
const UNREADABLE: &str = "unreadable";

/// The name of a client frame's field in `Frame`.
fn kind_of(body: &Body) -> &'static str {
    connection_kind(body)
        .or_else(|| message_kind(body))
        .or_else(|| call_kind(body))
        .unwrap_or(UNREADABLE)
}

fn connection_kind(body: &Body) -> Option<&'static str> {
    match body {
        Body::Identify(_) => Some("identify"),
        Body::ReAuth(_) => Some("re_auth"),
        Body::Ping(_) => Some("ping"),
        Body::Activity(_) => Some("activity"),
        _ => None,
    }
}

fn message_kind(body: &Body) -> Option<&'static str> {
    match body {
        Body::Send(_) => Some("send"),
        Body::Ack(_) => Some("ack"),
        Body::Edit(_) => Some("edit"),
        Body::Delete(_) => Some("delete"),
        Body::ReadUpTo(_) => Some("read_up_to"),
        Body::Request(_) => Some("request"),
        _ => None,
    }
}

fn call_kind(body: &Body) -> Option<&'static str> {
    match body {
        Body::CallInvite(_) => Some("call_invite"),
        Body::CallAccept(_) => Some("call_accept"),
        Body::CallDecline(_) => Some("call_decline"),
        Body::CallCancel(_) => Some("call_cancel"),
        Body::CallIce(_) => Some("call_ice"),
        Body::CallHangup(_) => Some("call_hangup"),
        // Counted together: the log names the person, so it must not tell of a camera.
        Body::CallRenegotiate(_) | Body::CallCamera(_) => Some("call_renegotiate"),
        _ => None,
    }
}

/// Bounds the end lines of sockets that never proved who they are: nothing else limits how
/// often a stranger opens one. Clones share the count. Sockets that sent `Identify` have a
/// count of their own, so that silent ones cannot hide an app whose token has expired.
#[derive(Debug, Clone, Default)]
pub(crate) struct StrangerLines {
    silent: Arc<Mutex<Second>>,
    refused: Arc<Mutex<Second>>,
}

#[derive(Debug, Default)]
struct Second {
    started: Option<Instant>,
    written: u32,
    left_out: u64,
}

impl StrangerLines {
    pub const PER_SECOND: u32 = 10;

    /// Whether a line may be written now; if so, how many were left out before it.
    fn take(&self, phase: Phase) -> Option<u64> {
        let count = match phase {
            Phase::Opened => &self.silent,
            Phase::Identifying | Phase::Ready => &self.refused,
        };
        let mut second = count.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let is_over = second
            .started
            .is_none_or(|started| now.duration_since(started) >= Duration::from_secs(1));
        if is_over {
            second.started = Some(now);
            second.written = 0;
        }
        if second.written == Self::PER_SECOND {
            second.left_out += 1;
            return None;
        }
        second.written += 1;
        Some(std::mem::take(&mut second.left_out))
    }
}

/// Lives as long as its socket. It writes "connection ended" at the first ending, so the
/// lines are in the order of what happened, and at the latest when it is dropped, so no way
/// out can forget the line.
#[derive(Debug)]
pub(crate) struct ConnectionLog {
    /// Only for the log. The id that decides a takeover is another one.
    connection: Uuid,
    opened_at: Instant,
    visit: Visit,
    user: Option<Uuid>,
    device: Option<Uuid>,
    phase: Phase,
    /// Whether calls and attachments are active.
    offer: (bool, bool),
    /// The line of the first ending is written.
    has_ended: bool,
    received: FrameCounts,
    sent: u32,
    strangers: StrangerLines,
}

impl ConnectionLog {
    pub fn open(strangers: StrangerLines) -> Self {
        Self {
            connection: Uuid::new_v4(),
            opened_at: Instant::now(),
            visit: Visit::None,
            user: None,
            device: None,
            phase: Phase::Opened,
            offer: (false, false),
            has_ended: false,
            received: FrameCounts::default(),
            sent: 0,
            strangers,
        }
    }

    /// The connection id and the visit id, for the few other lines about this connection.
    /// Never on a line with an IP address: a search for the visit would lead to it.
    pub fn ids(&self) -> (Uuid, Option<DisplayValue<Uuid>>) {
        (self.connection, self.visit.id().map(display))
    }

    fn holder(&self) -> (Option<DisplayValue<Uuid>>, Option<DisplayValue<Uuid>>) {
        (self.user.map(display), self.device.map(display))
    }

    /// The client sent `frame`; `None` when it cannot be read.
    pub fn received(&mut self, frame: Option<&Body>) {
        self.received.add(frame.map_or(UNREADABLE, kind_of));
        if let (Some(Body::Identify(identify)), Phase::Opened) = (frame, self.phase) {
            self.phase = Phase::Identifying;
            self.visit = Visit::of(identify.session_id.as_deref());
        }
    }

    pub fn sent(&mut self) {
        self.sent = self.sent.saturating_add(1);
    }

    /// The token says who this is.
    pub fn identified(&mut self, user: Uuid, device: Uuid) {
        self.user = Some(user);
        self.device = Some(device);
    }

    /// The device may connect, and this is what the connection can use.
    pub fn offered(&mut self, calls_active: bool, attachments_active: bool) {
        self.offer = (calls_active, attachments_active);
    }

    /// The client has its `Ready`.
    pub fn connected(&mut self) {
        self.phase = Phase::Ready;
        let (calls_active, attachments_active) = self.offer;
        let ((connection, session), (user, device)) = (self.ids(), self.holder());
        let session_id_usable = self.visit.usable();
        let ready_after_ms = milliseconds(self.opened_at.elapsed());
        tracing::info!(
            %connection, session, session_id_usable, user, device, calls_active,
            attachments_active, ready_after_ms, "device connected"
        );
    }

    /// Something ended the connection. What comes after the first ending does not count.
    pub fn end(&mut self, by: EndedBy, reason: EndReason, code: Option<u16>) {
        if std::mem::replace(&mut self.has_ended, true) {
            return;
        }
        let lines_left_out = match self.user {
            Some(_) => 0,
            None => match self.strangers.take(self.phase) {
                Some(left_out) => left_out,
                None => return,
            },
        };
        let is_flood = reason == EndReason::TOO_MANY_FRAMES;
        let frames = is_flood.then(|| self.received.by_kind());
        let ((connection, session), (user, device)) = (self.ids(), self.holder());
        let session_id_usable = self.visit.usable();
        let (phase, ended_by, reason) = (self.phase.name(), by.name(), reason.0);
        let lasted_ms = milliseconds(self.opened_at.elapsed());
        let (frames_in, frames_out) = (self.received.total(), self.sent);
        let (close_code, frames) = (code, frames.as_deref());
        let lines_left_out = (lines_left_out > 0).then_some(lines_left_out);
        tracing::info!(
            %connection, session, session_id_usable, user, device, phase, ended_by, reason,
            close_code, lasted_ms, frames_in, frames_out, frames, lines_left_out,
            "connection ended"
        );
    }
}

impl Drop for ConnectionLog {
    fn drop(&mut self) {
        self.end(EndedBy::Server, EndReason::ABORTED, None);
    }
}

fn milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
