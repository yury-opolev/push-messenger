//! Events for other services, written to `auth.outbox` in the same transaction as the
//! change they announce (spec §2). The worker (Plan 6) reads and deletes them: it sends
//! the emails and relays the user and device events to message-svc.
//!
//! Payloads (JSON):
//!
//! | kind | payload |
//! |---|---|
//! | `email.send` | `{user_id, to, template, params}` |
//! | `user.verified` | `{user_id}` |
//! | `user.deleted` | `{user_id}`: the account was deleted (the owner, an admin or the operator deleted an agent) |
//! | `user.password_reset` | `{user_id, reset_at}`: every device of the user is to be kicked |
//! | `agent.enrolled` | `{user_id, owner_user_id}`, and `computer_id` for the agent of a session |
//! | `session.archived` | `{user_id, owner_user_id, archived, changed_at}`: archived or back, and when (microseconds); an older change is ignored |
//! | `computers.changed` | `{user_id}`: read the person's computers and sessions again |
//! | `computer.changed` | `{user_id, computer_id, key_thumbprint, name, change, changed_at}`, for the audit trail. `change` is `connected` (with `connected_by`: `browser` or `code`, and `is_new`), `renamed` or `ended` (with `ended_by`: `owner`, `computer`, `time` or `operator`) |
//! | `device.registered` | `{user_id, device_id}`, and `owner_user_id` and `computer_id` for the agent of a session, since this event may come first |
//! | `device.revoked` | `{user_id, device_id}` |
//!
//! `reset_at` is in seconds since the Unix epoch, from the clock that sets the access
//! tokens' `iat`: message-svc refuses the tokens issued no later than that second.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// An email to send, by template. The worker renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Email {
    /// "Verify your address": `params.link` verifies it.
    VerifyEmail { link: String, handle: String },
    /// Someone signed up with an address that has a verified account already.
    AccountExists { handle: String },
    /// "Reset your password": `params.link` opens the reset page.
    ResetPassword { link: String },
    /// A computer that was not connected before is connected to the account now.
    ComputerConnected { name: String, by: ConnectedBy },
}

/// How a computer was connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectedBy {
    /// The person agreed in the browser.
    Browser,
    /// The person typed a code.
    Code,
}

impl ConnectedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Code => "code",
        }
    }
}

/// Who ended the connection of a computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedBy {
    /// The owner disconnected it, or reset their password.
    Owner,
    Computer,
    Time,
    /// The operator signed the owner out, disabled them, or switched password sign-in off.
    Operator,
}

impl EndedBy {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Computer => "computer",
            Self::Time => "time",
            Self::Operator => "operator",
        }
    }
}

/// What happened to a computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputerChange {
    Connected {
        by: ConnectedBy,
        /// It was not connected before.
        is_new: bool,
    },
    Renamed,
    Ended(EndedBy),
}

impl ComputerChange {
    /// Adds what happened to the payload of the event.
    fn describe(self, payload: &mut Value) {
        payload["change"] = json!(match self {
            Self::Connected { .. } => "connected",
            Self::Renamed => "renamed",
            Self::Ended(_) => "ended",
        });
        match self {
            Self::Connected { by, is_new } => {
                payload["connected_by"] = json!(by.as_str());
                payload["is_new"] = json!(is_new);
            }
            Self::Renamed => {}
            Self::Ended(by) => payload["ended_by"] = json!(by.as_str()),
        }
    }
}

/// How many minutes an email link stays valid; the templates say so.
pub const LINK_MINUTES: u64 = 30;

impl Email {
    fn template(&self) -> &'static str {
        match self {
            Self::VerifyEmail { .. } => "verify_email",
            Self::AccountExists { .. } => "account_exists",
            Self::ResetPassword { .. } => "reset_password",
            Self::ComputerConnected { .. } => "computer_connected",
        }
    }

    fn params(&self) -> Value {
        match self {
            Self::VerifyEmail { link, handle } => {
                json!({"link": link, "handle": handle, "expires_in_minutes": LINK_MINUTES})
            }
            Self::AccountExists { handle } => json!({"handle": handle}),
            Self::ResetPassword { link } => {
                json!({"link": link, "expires_in_minutes": LINK_MINUTES})
            }
            Self::ComputerConnected { name, by } => {
                json!({"name": name, "connected_by": by.as_str()})
            }
        }
    }
}

/// One outbox event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    EmailSend {
        user_id: Uuid,
        to: String,
        email: Email,
    },
    UserVerified {
        user_id: Uuid,
    },
    /// A verified account was deleted (disabled): peers see it as a tombstone.
    UserDeleted {
        user_id: Uuid,
    },
    AgentEnrolled {
        user_id: Uuid,
        owner_user_id: Uuid,
    },
    /// [`Event::AgentEnrolled`] for the agent of a session.
    SessionAgentEnrolled {
        user_id: Uuid,
        owner_user_id: Uuid,
        computer_id: Uuid,
    },
    /// [`Event::DeviceRegistered`] for the agent of a session.
    SessionDeviceRegistered {
        user_id: Uuid,
        device_id: Uuid,
        owner_user_id: Uuid,
        computer_id: Uuid,
    },
    /// The agent of a session was archived, or came back, at `changed_at`.
    SessionArchived {
        user_id: Uuid,
        owner_user_id: Uuid,
        archived: bool,
        changed_at: DateTime<Utc>,
    },
    /// A computer of the person, or a session on it, came, went or got another name.
    ComputersChanged {
        user_id: Uuid,
    },
    /// What happened to one computer of the person. It never holds a code or a token.
    ComputerChanged {
        user_id: Uuid,
        computer_id: Uuid,
        key_thumbprint: String,
        /// The name after the change.
        name: String,
        change: ComputerChange,
        changed_at: DateTime<Utc>,
    },
    UserPasswordReset {
        user_id: Uuid,
        /// When the password was reset, in seconds since the Unix epoch: the clock that
        /// sets the access tokens' `iat`.
        reset_at: i64,
    },
    DeviceRegistered {
        user_id: Uuid,
        device_id: Uuid,
    },
    DeviceRevoked {
        user_id: Uuid,
        device_id: Uuid,
    },
}

impl Event {
    /// The `kind` column.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::EmailSend { .. } => "email.send",
            Self::UserVerified { .. } => "user.verified",
            Self::UserDeleted { .. } => "user.deleted",
            Self::AgentEnrolled { .. } | Self::SessionAgentEnrolled { .. } => "agent.enrolled",
            Self::SessionArchived { .. } => "session.archived",
            Self::ComputersChanged { .. } => "computers.changed",
            Self::ComputerChanged { .. } => "computer.changed",
            Self::UserPasswordReset { .. } => "user.password_reset",
            Self::DeviceRegistered { .. } | Self::SessionDeviceRegistered { .. } => {
                "device.registered"
            }
            Self::DeviceRevoked { .. } => "device.revoked",
        }
    }

    /// The `payload` column.
    pub fn payload(&self) -> Value {
        match self {
            Self::EmailSend { user_id, to, email } => json!({
                "user_id": user_id,
                "to": to,
                "template": email.template(),
                "params": email.params(),
            }),
            Self::UserVerified { user_id }
            | Self::UserDeleted { user_id }
            | Self::ComputersChanged { user_id } => {
                json!({"user_id": user_id})
            }
            Self::AgentEnrolled {
                user_id,
                owner_user_id,
            } => json!({"user_id": user_id, "owner_user_id": owner_user_id}),
            Self::SessionArchived {
                user_id,
                owner_user_id,
                archived,
                changed_at,
            } => json!({
                "user_id": user_id, "owner_user_id": owner_user_id,
                "archived": archived, "changed_at": changed_at.timestamp_micros(),
            }),
            Self::SessionAgentEnrolled {
                user_id,
                owner_user_id,
                computer_id,
            } => json!({
                "user_id": user_id, "owner_user_id": owner_user_id, "computer_id": computer_id,
            }),
            Self::SessionDeviceRegistered {
                user_id,
                device_id,
                owner_user_id,
                computer_id,
            } => json!({
                "user_id": user_id, "device_id": device_id, "owner_user_id": owner_user_id,
                "computer_id": computer_id,
            }),
            Self::ComputerChanged { .. } => self.computer_payload(),
            Self::UserPasswordReset { user_id, reset_at } => {
                json!({"user_id": user_id, "reset_at": reset_at})
            }
            Self::DeviceRegistered { user_id, device_id }
            | Self::DeviceRevoked { user_id, device_id } => {
                json!({"user_id": user_id, "device_id": device_id})
            }
        }
    }

    fn computer_payload(&self) -> Value {
        let Self::ComputerChanged {
            user_id,
            computer_id,
            key_thumbprint,
            name,
            change,
            changed_at,
        } = self
        else {
            return Value::Null;
        };
        let at = changed_at.timestamp_micros();
        let mut payload = json!({
            "user_id": user_id, "computer_id": computer_id,
            "key_thumbprint": key_thumbprint, "name": name, "changed_at": at,
        });
        change.describe(&mut payload);
        payload
    }
}

/// Writes `event` in the caller's transaction.
pub(crate) async fn write(connection: &mut PgConnection, event: &Event) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO auth.outbox (event_id, kind, payload) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(event.kind())
        .bind(event.payload())
        .execute(connection)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_events_carry_the_template_and_its_params() {
        let user_id = Uuid::now_v7();
        let event = Event::EmailSend {
            user_id,
            to: "alice@example.com".to_owned(),
            email: Email::VerifyEmail {
                link: "https://api.example.com/v1/auth/verify?token=t".to_owned(),
                handle: "alice".to_owned(),
            },
        };
        assert_eq!(event.kind(), "email.send");
        assert_eq!(
            event.payload(),
            json!({
                "user_id": user_id,
                "to": "alice@example.com",
                "template": "verify_email",
                "params": {
                    "link": "https://api.example.com/v1/auth/verify?token=t",
                    "handle": "alice",
                    "expires_in_minutes": 30,
                },
            })
        );
    }

    #[test]
    fn user_and_device_events_carry_their_ids() {
        let (user_id, device_id) = (Uuid::now_v7(), Uuid::now_v7());
        let cases = [
            (Event::UserVerified { user_id }, "user.verified"),
            (Event::UserDeleted { user_id }, "user.deleted"),
            (
                Event::UserPasswordReset {
                    user_id,
                    reset_at: 1_760_000_000,
                },
                "user.password_reset",
            ),
            (
                Event::DeviceRegistered { user_id, device_id },
                "device.registered",
            ),
            (
                Event::DeviceRevoked { user_id, device_id },
                "device.revoked",
            ),
        ];
        for (event, kind) in cases {
            assert_eq!(event.kind(), kind);
            assert_eq!(event.payload()["user_id"], json!(user_id));
        }
        assert_eq!(
            Event::DeviceRevoked { user_id, device_id }.payload()["device_id"],
            json!(device_id)
        );
        assert_eq!(
            Event::UserPasswordReset {
                user_id,
                reset_at: 1_760_000_000
            }
            .payload()["reset_at"],
            json!(1_760_000_000)
        );
    }
}
