//! The SDK's one error type. Every error has a stable, machine-readable [`code`] that
//! bindings pass on as a string, and says whether the same call may succeed later
//! ([`is_retryable`]).
//!
//! [`code`]: SdkError::code
//! [`is_retryable`]: SdkError::is_retryable

use push_proto::v1::ErrorCode;

use crate::audit::AuditDisclosure;

/// Why an SDK call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SdkError {
    /// The input breaks a rule the server shares (spec §8.3): nothing was stored or sent.
    #[error("invalid: {0}")]
    Invalid(String),
    /// No device is signed in on this client: sign in (again).
    #[error("not signed in")]
    NotSignedIn,
    /// The server revoked this device: it does not reconnect until the app connects
    /// again.
    #[error("this device was removed")]
    DeviceRemoved,
    /// The same app data was opened elsewhere (another window, a copy restored on another
    /// machine) and that copy took over the connection. The device is still signed in;
    /// it does not reconnect until the app connects again.
    #[error("this device was opened elsewhere")]
    OpenedElsewhere,
    /// The session of this agent is open in another program. It does not reconnect until the
    /// app connects again.
    #[error("the session is open in another program")]
    SessionInUse,
    /// No connection to the server came up within the request timeout.
    #[error("offline: no connection to the server")]
    Offline,
    /// The connection dropped before the answer came; the request may or may not have
    /// been carried out.
    #[error("the connection dropped before the answer")]
    Disconnected,
    /// The server refused the request. `code` is the gateway's error code
    /// (`not_contact`, `invite_not_found`, …) or auth-svc's (`invalid_credentials`,
    /// `email_not_verified`, …).
    #[error("{code}: {message}")]
    Server {
        code: String,
        message: String,
        retryable: bool,
        /// Rate limited: when the same request may succeed.
        retry_after_s: Option<u32>,
        /// `waiting_for_owner`: the id (a UUID) of the agent's action that waits for its
        /// owner ([`crate::OutgoingAction::action_id`]).
        action_id: Option<String>,
    },
    /// `audit_notice_changed`: the audit notice changed since the user confirmed it, so
    /// the redeem changed nothing. Show `audit`, the current notice, and redeem again with
    /// the new confirmation. Not retryable unchanged.
    #[error("audit_notice_changed: {message}")]
    AuditNoticeChanged {
        message: String,
        audit: AuditDisclosure,
    },
    /// `contact_requests_paused`: too many of the user's contact requests were refused or
    /// declined, so the user can send none before `until_ms` (milliseconds since the Unix
    /// epoch). Invites, chats and accepting requests go on. Not retryable: the app asks again
    /// only when the user does.
    #[error("contact_requests_paused: {message}")]
    ContactRequestsPaused {
        message: String,
        until_ms: i64,
        retry_after_s: Option<u32>,
    },
    /// The request was sent and no answer came in time: it may or may not have been
    /// carried out, so repeating it unchanged could do it twice. Not retryable; check
    /// what the server holds first.
    #[error("no answer from the server in time")]
    Timeout,
    /// The server answered something this client does not understand (a protocol
    /// mismatch). Repeating the call does not help.
    #[error("unexpected answer: {0}")]
    UnexpectedAnswer(String),
    /// The connection to the server could not be stopped in time (a sign-out or sign-in
    /// must not change local data while it runs): nothing was changed; try again.
    #[error("the connection did not stop in time")]
    ConnectionBusy,
    /// The server could not be reached.
    #[error("network: {0}")]
    Network(String),
    /// A downloaded file does not match its SHA-256 or its `Content-Digest`: its bytes
    /// were never handed to the app. Repeating the download unchanged does not help.
    #[error("integrity_error: {0}")]
    Integrity(String),
    /// The local database failed.
    #[error("local storage: {0}")]
    Storage(String),
    /// The local database is encrypted and the key given is wrong, or none was given
    /// (or a key was given for a database that is not encrypted). Nothing was changed.
    #[error("the database key is wrong or missing")]
    WrongKey,
    /// A key was given, but the SQLite linked into the program cannot encrypt (another
    /// crate brought a plain SQLite): the key would be ignored and the data written in
    /// plaintext, so nothing was opened or changed.
    #[error(
        "database encryption is unavailable: the linked SQLite is not SQLite3 Multiple Ciphers"
    )]
    EncryptionUnavailable,
    /// The app's secret store failed.
    #[error("secret store: {0}")]
    Secrets(String),
    /// The app's agent-key signer failed: its code and message ([`crate::SignerError`]).
    /// Nothing was sent.
    #[error("signer: {0}")]
    Signer(String),
    /// The client was closed.
    #[error("the client is closed")]
    Closed,
}

impl SdkError {
    /// The stable code of the error: the server's code for [`SdkError::Server`], else
    /// the variant's name in snake case.
    pub fn code(&self) -> &str {
        match self {
            Self::Server { code, .. } => code,
            Self::AuditNoticeChanged { .. } | Self::ContactRequestsPaused { .. } => {
                self.refusal_code()
            }
            Self::Invalid(_) => "invalid",
            Self::UnexpectedAnswer(_) => "unexpected_answer",
            Self::Network(_) => "network",
            Self::Integrity(_) => "integrity_error",
            Self::Storage(_) => "storage",
            Self::Secrets(_) => "secrets",
            Self::Signer(_) => "signer",
            _ => self.stop_code().unwrap_or_else(|| self.state_code()),
        }
    }

    /// The code of what stopped the connection until the app acts.
    fn stop_code(&self) -> Option<&'static str> {
        match self {
            Self::DeviceRemoved => Some("device_removed"),
            Self::OpenedElsewhere => Some("opened_elsewhere"),
            Self::SessionInUse => Some("session_in_use"),
            _ => None,
        }
    }

    /// The code of a server's refusal that has a variant of its own.
    fn refusal_code(&self) -> &'static str {
        match self {
            Self::AuditNoticeChanged { .. } => "audit_notice_changed",
            _ => "contact_requests_paused",
        }
    }

    /// The code of an error that carries no detail.
    fn state_code(&self) -> &'static str {
        match self {
            Self::NotSignedIn => "not_signed_in",
            Self::Offline => "offline",
            Self::Disconnected => "disconnected",
            Self::Timeout => "timeout",
            Self::ConnectionBusy => "connection_busy",
            Self::WrongKey => "wrong_key",
            Self::EncryptionUnavailable => "encryption_unavailable",
            _ => "closed",
        }
    }

    /// Whether the same call may succeed later, unchanged.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Offline | Self::Disconnected | Self::Network(_) | Self::ConnectionBusy => true,
            Self::Server { retryable, .. } => *retryable,
            _ => false,
        }
    }

    /// `waiting_for_owner`: the id of the agent's action that waits for its owner.
    pub fn action_id(&self) -> Option<&str> {
        match self {
            Self::Server { action_id, .. } => action_id.as_deref(),
            _ => None,
        }
    }

    /// When the same call may succeed, in seconds: rate limited, or contact requests paused.
    pub fn retry_after_s(&self) -> Option<u32> {
        match self {
            Self::Server { retry_after_s, .. }
            | Self::ContactRequestsPaused { retry_after_s, .. } => *retry_after_s,
            _ => None,
        }
    }

    /// `contact_requests_paused`: when the pause ends, in milliseconds since the Unix epoch.
    pub fn paused_until_ms(&self) -> Option<i64> {
        match self {
            Self::ContactRequestsPaused { until_ms, .. } => Some(*until_ms),
            _ => None,
        }
    }

    /// `audit_notice_changed`: the current audit notice.
    pub fn audit_notice(&self) -> Option<&AuditDisclosure> {
        match self {
            Self::AuditNoticeChanged { audit, .. } => Some(audit),
            _ => None,
        }
    }

    /// A gateway `Error` frame.
    pub(crate) fn from_frame(error: &push_proto::v1::Error) -> Self {
        let audit = AuditDisclosure::from_wire(error.audit.as_ref());
        if let (ErrorCode::AuditNoticeChanged, Some(audit)) = (error.code(), audit) {
            let message = error.message.clone();
            return Self::AuditNoticeChanged { message, audit };
        }
        if let (ErrorCode::ContactRequestsPaused, Some(until)) = (error.code(), error.paused_until)
        {
            return Self::ContactRequestsPaused {
                message: error.message.clone(),
                until_ms: until / 1_000,
                retry_after_s: error.retry_after_s,
            };
        }
        Self::Server {
            code: error_code_name(error.code()),
            message: error.message.clone(),
            retryable: error.retryable,
            retry_after_s: error.retry_after_s,
            action_id: action_id(error.action_id.as_deref()),
        }
    }
}

/// An action id from the wire's 16 bytes, as a UUID string; `None` when absent or broken.
pub(crate) fn action_id(bytes: Option<&[u8]>) -> Option<String> {
    bytes
        .and_then(|bytes| uuid::Uuid::from_slice(bytes).ok())
        .map(|id| id.to_string())
}

impl From<rusqlite::Error> for SdkError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

/// `ERROR_CODE_NOT_CONTACT` → `not_contact`.
pub(crate) fn error_code_name(code: ErrorCode) -> String {
    code.as_str_name()
        .trim_start_matches("ERROR_CODE_")
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_errors_keep_the_server_code_and_say_whether_to_retry() {
        let frame = push_proto::v1::Error {
            code: ErrorCode::RateLimited.into(),
            message: "slow down".to_owned(),
            retryable: true,
            retry_after_s: Some(7),
            ..Default::default()
        };
        let error = SdkError::from_frame(&frame);
        assert_eq!(error.code(), "rate_limited");
        assert!(error.is_retryable());
        assert_eq!(
            error,
            SdkError::Server {
                code: "rate_limited".to_owned(),
                message: "slow down".to_owned(),
                retryable: true,
                retry_after_s: Some(7),
                action_id: None,
            }
        );
        assert_eq!(error.action_id(), None);
        assert_eq!(error_code_name(ErrorCode::NotContact), "not_contact");
    }

    #[test]
    fn a_waiting_action_is_named_by_its_id() {
        let action = uuid::Uuid::now_v7();
        let frame = push_proto::v1::Error {
            code: ErrorCode::WaitingForOwner.into(),
            message: "waits for the owner".to_owned(),
            action_id: Some(action.as_bytes().to_vec()),
            ..Default::default()
        };
        let error = SdkError::from_frame(&frame);
        assert_eq!(error.code(), "waiting_for_owner");
        assert!(!error.is_retryable());
        assert_eq!(error.action_id(), Some(action.to_string().as_str()));
        let broken = push_proto::v1::Error {
            action_id: Some(vec![1, 2, 3]),
            ..frame
        };
        assert_eq!(SdkError::from_frame(&broken).action_id(), None);
        assert_eq!(
            error_code_name(ErrorCode::NotAllowedByOwner),
            "not_allowed_by_owner"
        );
    }

    #[test]
    fn local_errors_have_their_own_codes() {
        assert_eq!(SdkError::Offline.code(), "offline");
        assert!(SdkError::Offline.is_retryable());
        assert_eq!(SdkError::Invalid("empty".to_owned()).code(), "invalid");
        assert!(!SdkError::DeviceRemoved.is_retryable());
        assert_eq!(SdkError::OpenedElsewhere.code(), "opened_elsewhere");
        assert_eq!(SdkError::SessionInUse.code(), "session_in_use");
        assert_eq!(SdkError::WrongKey.code(), "wrong_key");
        assert!(!SdkError::WrongKey.is_retryable());
        assert!(!SdkError::NotSignedIn.is_retryable());
        let signer = SdkError::Signer("NTE_BAD_KEYSET: the key does not exist".to_owned());
        assert_eq!(signer.code(), "signer");
        assert!(!signer.is_retryable());
        assert_eq!(
            signer.to_string(),
            "signer: NTE_BAD_KEYSET: the key does not exist"
        );
    }

    #[test]
    fn a_changed_audit_notice_carries_the_current_one() {
        let notice = push_proto::v1::AuditDisclosure {
            recorded: true,
            retention_days: 30,
            ..Default::default()
        };
        let frame = push_proto::v1::Error {
            code: ErrorCode::AuditNoticeChanged.into(),
            message: "the notice changed".to_owned(),
            audit: Some(notice),
            ..Default::default()
        };
        let error = SdkError::from_frame(&frame);
        assert_eq!(error.code(), "audit_notice_changed");
        assert!(!error.is_retryable());
        assert_eq!(
            error.to_string(),
            "audit_notice_changed: the notice changed"
        );
        assert_eq!(
            error.audit_notice().map(|audit| audit.retention_days),
            Some(30)
        );
        let bare = SdkError::from_frame(&push_proto::v1::Error {
            audit: None,
            ..frame
        });
        assert_eq!(bare.code(), "audit_notice_changed", "the server's code");
        assert_eq!(bare.audit_notice(), None);
        assert_eq!(SdkError::Closed.code(), "closed");
        assert_eq!(SdkError::Disconnected.code(), "disconnected");
    }

    #[test]
    fn a_pause_of_contact_requests_says_when_it_ends() {
        let frame = push_proto::v1::Error {
            code: ErrorCode::ContactRequestsPaused.into(),
            message: "contact requests are paused".to_owned(),
            retry_after_s: Some(60),
            paused_until: Some(1_790_000_000_123_456),
            ..Default::default()
        };
        let error = SdkError::from_frame(&frame);
        assert_eq!(error.code(), "contact_requests_paused");
        assert_eq!(error.paused_until_ms(), Some(1_790_000_000_123));
        assert_eq!(error.retry_after_s(), Some(60));
        assert!(!error.is_retryable());
        let timeless = SdkError::from_frame(&push_proto::v1::Error {
            paused_until: None,
            ..frame
        });
        assert_eq!(timeless.code(), "contact_requests_paused");
        assert_eq!(timeless.paused_until_ms(), None);
        assert_eq!(timeless.retry_after_s(), Some(60));
        assert_eq!(SdkError::Offline.retry_after_s(), None);
        assert_eq!(
            error_code_name(ErrorCode::ContactUnavailable),
            "contact_unavailable"
        );
    }

    #[test]
    fn a_file_that_fails_its_digest_is_an_integrity_error() {
        let error = SdkError::Integrity("the file does not match its SHA-256".to_owned());
        assert_eq!(error.code(), "integrity_error");
        assert!(!error.is_retryable());
        assert_eq!(
            error.to_string(),
            "integrity_error: the file does not match its SHA-256"
        );
    }

    #[test]
    fn an_unanswered_or_misunderstood_request_is_not_retryable() {
        assert_eq!(SdkError::Timeout.code(), "timeout");
        assert!(!SdkError::Timeout.is_retryable());
        let mismatch = SdkError::UnexpectedAnswer("x".to_owned());
        assert_eq!(mismatch.code(), "unexpected_answer");
        assert!(!mismatch.is_retryable());
        assert_eq!(SdkError::ConnectionBusy.code(), "connection_busy");
        assert!(SdkError::ConnectionBusy.is_retryable());
    }
}
