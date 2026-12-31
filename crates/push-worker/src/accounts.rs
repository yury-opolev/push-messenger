//! auth-svc's user and device events, applied in message-svc through its `Accounts` API.

use std::sync::Arc;
use std::time::Duration;

use push_credentials::ReloadableSecret;
use push_proto::id_bytes;
use push_proto::internal::v1::accounts_client::AccountsClient;
use push_proto::internal::v1::{
    AccountAgent, AccountDevice, AccountUser, ArchivedSession, BootRequest,
};
use serde_json::Value;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tonic::codegen::InterceptedService;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};
use uuid::Uuid;

use crate::queue::Outcome;

/// How long connecting to message-svc may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// One of auth-svc's user and device events (spec §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountEvent {
    AgentEnrolled {
        user: Uuid,
        owner: Uuid,
    },
    /// The agent of a session on `computer`.
    SessionAgentEnrolled {
        user: Uuid,
        owner: Uuid,
        computer: Uuid,
    },
    /// A device of such an agent. It enrolls the agent too, since it may come first.
    SessionDeviceRegistered {
        user: Uuid,
        device: Uuid,
        owner: Uuid,
        computer: Uuid,
    },
    UserVerified {
        user: Uuid,
    },
    /// The account was deleted (the owner, an admin or the operator deleted an agent).
    UserDeleted {
        user: Uuid,
    },
    DeviceRegistered {
        user: Uuid,
        device: Uuid,
    },
    DeviceRevoked {
        user: Uuid,
        device: Uuid,
    },
    /// The agent of a session was archived, or came back, at `at` (microseconds).
    SessionArchived {
        user: Uuid,
        owner: Uuid,
        archived: bool,
        at: i64,
    },
    /// Something about the person's computers or their sessions changed.
    ComputersChanged {
        user: Uuid,
    },
    /// `reset_at`: auth-svc's time of the reset, in seconds since the Unix epoch; `None` in
    /// an event written before auth-svc sent it.
    PasswordReset {
        user: Uuid,
        reset_at: Option<i64>,
    },
}

impl AccountEvent {
    /// The event in an outbox row: `None` if `kind` is not an account event, an error if
    /// the payload does not fit the kind.
    pub fn parse(kind: &str, payload: &Value) -> Option<Result<Self, String>> {
        let payload = Payload {
            kind,
            fields: payload,
        };
        Some(match kind {
            "agent.enrolled" => payload.agent_enrolled(),
            "user.verified" => payload.user().map(|user| Self::UserVerified { user }),
            "user.deleted" => payload.user().map(|user| Self::UserDeleted { user }),
            "session.archived" => payload.session_archived(),
            "computers.changed" => payload.user().map(|user| Self::ComputersChanged { user }),
            "user.password_reset" => payload.password_reset(),
            "device.registered" => payload.device_registered(),
            "device.revoked" => payload
                .device()
                .map(|(user, device)| Self::DeviceRevoked { user, device }),
            _ => return None,
        })
    }
}

/// The payload of an outbox row, with its kind for the errors.
struct Payload<'a> {
    kind: &'a str,
    fields: &'a Value,
}

impl Payload<'_> {
    fn id(&self, name: &str) -> Result<Uuid, String> {
        self.fields[name]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(|| self.invalid(name))
    }

    fn invalid(&self, name: &str) -> String {
        format!("{}: the payload has no valid {name}", self.kind)
    }

    fn user(&self) -> Result<Uuid, String> {
        self.id("user_id")
    }

    fn device(&self) -> Result<(Uuid, Uuid), String> {
        Ok((self.user()?, self.id("device_id")?))
    }

    /// Only the events of a session agent name a computer.
    fn computer(&self) -> Result<Option<Uuid>, String> {
        match &self.fields["computer_id"] {
            Value::Null => Ok(None),
            _ => self.id("computer_id").map(Some),
        }
    }

    fn agent_enrolled(&self) -> Result<AccountEvent, String> {
        let (user, owner) = (self.user()?, self.id("owner_user_id")?);
        if user == owner {
            return Err("agent.enrolled: self target".to_owned());
        }
        Ok(match self.computer()? {
            Some(computer) => AccountEvent::SessionAgentEnrolled {
                user,
                owner,
                computer,
            },
            None => AccountEvent::AgentEnrolled { user, owner },
        })
    }

    fn device_registered(&self) -> Result<AccountEvent, String> {
        let (user, device) = self.device()?;
        Ok(match self.computer()? {
            Some(computer) => AccountEvent::SessionDeviceRegistered {
                user,
                device,
                owner: self.id("owner_user_id")?,
                computer,
            },
            None => AccountEvent::DeviceRegistered { user, device },
        })
    }

    fn session_archived(&self) -> Result<AccountEvent, String> {
        let archived = self.fields["archived"].as_bool();
        let at = self.fields["changed_at"].as_i64();
        Ok(AccountEvent::SessionArchived {
            user: self.user()?,
            owner: self.id("owner_user_id")?,
            archived: archived.ok_or_else(|| self.invalid("archived"))?,
            at: at.ok_or_else(|| self.invalid("changed_at"))?,
        })
    }

    fn password_reset(&self) -> Result<AccountEvent, String> {
        let user = self.user()?;
        let reset_at = match &self.fields["reset_at"] {
            Value::Null => None,
            value => Some(
                value
                    .as_i64()
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| self.invalid("reset_at"))?,
            ),
        };
        Ok(AccountEvent::PasswordReset { user, reset_at })
    }
}

/// message-svc's `Accounts` API. Calls are idempotent and order-independent there, so the
/// queue's at-least-once, any-order delivery is safe.
#[derive(Debug, Clone)]
pub struct Accounts {
    client: AccountsClient<InterceptedService<Channel, Bearer>>,
}

impl Accounts {
    /// Watches the opaque serving identity on the existing authenticated Accounts channel.
    /// A changed boot wakes reconciliation; outages retry without touching account state.
    pub(crate) async fn watch_boots(self, changed: Arc<Notify>, shutdown: CancellationToken) {
        let mut previous = None;
        let mut attempts: i32 = 0;
        loop {
            let result = tokio::select! {
                () = shutdown.cancelled() => return,
                result = self.boot() => result,
            };
            match result {
                Ok(boot) => {
                    attempts = 0;
                    if previous != Some(boot) {
                        previous = Some(boot);
                        changed.notify_one();
                    }
                }
                Err(status) => {
                    attempts = attempts.saturating_add(1);
                    tracing::warn!(attempts, last_error_code = ?status.code(), "Accounts boot check failed; retrying");
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    }

    pub(crate) async fn boot(&self) -> Result<Uuid, Status> {
        let reply = self.client.clone().boot(BootRequest {}).await?.into_inner();
        Uuid::from_slice(&reply.boot_id)
            .map_err(|_| Status::data_loss("invalid Accounts boot identity"))
    }

    /// A client for message-svc's Accounts API at `url` (`http://host:50052`) that presents `token`, the
    /// shared internal token message-svc requires for this API. It connects on first use
    /// and reconnects by itself.
    pub fn new(url: &str, token: &str) -> Result<Self, String> {
        Self::with_bearer(url, ReloadableSecret::fixed(bearer(token)?))
    }

    /// Like [`Accounts::new`], presenting the current value of `bearer` (see [`bearer`])
    /// on every call, so a reloaded token is used at once.
    pub fn with_bearer(
        url: &str,
        bearer: ReloadableSecret<MetadataValue<Ascii>>,
    ) -> Result<Self, String> {
        let channel = Endpoint::from_shared(url.to_owned())
            .map_err(|_| "not a valid message-svc URL".to_owned())?
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(CALL_TIMEOUT)
            .connect_lazy();
        Ok(Self {
            client: AccountsClient::with_interceptor(channel, Bearer(bearer)),
        })
    }

    /// Applies `event`. A refusal that can never change (a malformed id, a device id of
    /// another user) is poison; anything else is retried.
    pub async fn apply(&self, event: AccountEvent) -> Outcome {
        let mut client = self.client.clone();
        let user_message = |user: Uuid, reset_at: Option<i64>| AccountUser {
            user_id: id_bytes(user),
            reset_at: reset_at.unwrap_or(0),
        };
        let device_message = |user: Uuid, device: Uuid| AccountDevice {
            user_id: id_bytes(user),
            device_id: id_bytes(device),
        };
        let result = match event {
            AccountEvent::AgentEnrolled { user, owner } => {
                enroll(&mut client, (user, owner), None).await
            }
            AccountEvent::UserVerified { user } => client
                .user_verified(user_message(user, None))
                .await
                .map(|_| ()),
            AccountEvent::UserDeleted { user } => client
                .user_deleted(user_message(user, None))
                .await
                .map(|_| ()),
            AccountEvent::PasswordReset { user, reset_at } => client
                .password_reset(user_message(user, reset_at))
                .await
                .map(|_| ()),
            AccountEvent::DeviceRegistered { user, device } => client
                .device_registered(device_message(user, device))
                .await
                .map(|_| ()),
            AccountEvent::DeviceRevoked { user, device } => client
                .device_revoked(device_message(user, device))
                .await
                .map(|_| ()),
            of_session => apply_to_session(&mut client, of_session).await,
        };
        match result {
            Ok(()) => Outcome::Done,
            Err(status) => outcome(&status),
        }
    }

    /// Reports the change of a computer in the event `id`.
    pub(crate) async fn computer_changed(&self, id: Uuid, payload: &Value) -> Outcome {
        let change = match crate::computers::change(id, payload) {
            Ok(change) => change,
            Err(reason) => return Outcome::Poison(reason),
        };
        match self.client.clone().computer_changed(change).await {
            Ok(_) => Outcome::Done,
            Err(status) => outcome(&status),
        }
    }
}

/// Enrolls an agent; `computer` for the agent of a session.
async fn enroll(
    client: &mut AccountsClient<InterceptedService<Channel, Bearer>>,
    (user, owner): (Uuid, Uuid),
    computer: Option<Uuid>,
) -> Result<(), Status> {
    let agent = AccountAgent {
        user_id: id_bytes(user),
        owner_user_id: id_bytes(owner),
        computer_id: computer.map(id_bytes).unwrap_or_default(),
    };
    client.agent_enrolled(agent).await.map(|_| ())
}

/// Applies an event about computers and the agents of their sessions.
async fn apply_to_session(
    client: &mut AccountsClient<InterceptedService<Channel, Bearer>>,
    event: AccountEvent,
) -> Result<(), Status> {
    match event {
        AccountEvent::SessionAgentEnrolled {
            user,
            owner,
            computer,
        } => enroll(client, (user, owner), Some(computer)).await,
        AccountEvent::SessionDeviceRegistered {
            user,
            device,
            owner,
            computer,
        } => {
            let device = AccountDevice {
                user_id: id_bytes(user),
                device_id: id_bytes(device),
            };
            register_session_device(client, device, (user, owner, computer)).await
        }
        AccountEvent::SessionArchived {
            user,
            owner,
            archived,
            at,
        } => archive(client, (user, owner), (archived, at)).await,
        AccountEvent::ComputersChanged { user } => client
            .computers_changed(AccountUser {
                user_id: id_bytes(user),
                reset_at: 0,
            })
            .await
            .map(|_| ()),
        _ => Err(Status::invalid_argument("not an event of a session")),
    }
}

async fn archive(
    client: &mut AccountsClient<InterceptedService<Channel, Bearer>>,
    (user, owner): (Uuid, Uuid),
    (archived, changed_at): (bool, i64),
) -> Result<(), Status> {
    let session = ArchivedSession {
        user_id: id_bytes(user),
        owner_user_id: id_bytes(owner),
        archived,
        changed_at,
    };
    client.session_archived(session).await.map(|_| ())
}

/// Registers a device of a session agent, after its enrollment: this event may be the first.
async fn register_session_device(
    client: &mut AccountsClient<InterceptedService<Channel, Bearer>>,
    device: AccountDevice,
    (user, owner, computer): (Uuid, Uuid, Uuid),
) -> Result<(), Status> {
    enroll(client, (user, owner), Some(computer)).await?;
    client.device_registered(device).await.map(|_| ())
}

/// `authorization` metadata presenting `token`, never indexed by HTTP/2 or shown in header
/// dumps.
pub fn bearer(token: &str) -> Result<MetadataValue<Ascii>, String> {
    let mut bearer: MetadataValue<Ascii> = format!("Bearer {token}")
        .parse()
        .map_err(|_| "the Accounts token cannot be sent as metadata".to_owned())?;
    bearer.set_sensitive(true);
    Ok(bearer)
}

/// Adds `authorization: Bearer <token>` to every call: its value at the time of the call.
#[derive(Clone)]
struct Bearer(ReloadableSecret<MetadataValue<Ascii>>);

impl std::fmt::Debug for Bearer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Bearer(<redacted>)")
    }
}

impl Interceptor for Bearer {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        let bearer = MetadataValue::clone(&self.0.current());
        request.metadata_mut().insert("authorization", bearer);
        Ok(request)
    }
}

/// Refusals that no retry can change are poison; the rest (unavailable, aborted,
/// deadline exceeded, transport errors, and unauthenticated: a token to fix in the
/// configuration) are retried for as long as it takes, since message-svc must learn every
/// account event eventually.
fn outcome(status: &Status) -> Outcome {
    let reason = format!("message-svc answered {:?}", status.code());
    match status.code() {
        Code::InvalidArgument
        | Code::PermissionDenied
        | Code::NotFound
        | Code::AlreadyExists
        | Code::FailedPrecondition
        | Code::OutOfRange => Outcome::Poison(reason),
        _ => Outcome::Failed {
            reason,
            max_attempts: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn account_payloads_parse_and_other_kinds_are_not_ours() {
        let (user, device) = (Uuid::now_v7(), Uuid::now_v7());
        let both = json!({"user_id": user, "device_id": device});
        assert!(matches!(
            AccountEvent::parse(
                "agent.enrolled",
                &json!({"user_id": user, "owner_user_id": device})
            ),
            Some(Ok(_))
        ));
        // A session agent that names no owner, or a computer that is none, is a mistake: it
        // must not pass as an ordinary account.
        for payload in [
            json!({"user_id": user, "device_id": device, "computer_id": user}),
            json!({"user_id": user, "device_id": device, "owner_user_id": user, "computer_id": 7}),
        ] {
            let parsed = AccountEvent::parse("device.registered", &payload);
            assert!(matches!(parsed, Some(Err(_))), "{payload}");
        }
        assert_eq!(
            AccountEvent::parse("device.revoked", &both),
            Some(Ok(AccountEvent::DeviceRevoked { user, device }))
        );
        assert_eq!(
            AccountEvent::parse(
                "user.password_reset",
                &json!({"user_id": user, "reset_at": 1_760_000_000})
            ),
            Some(Ok(AccountEvent::PasswordReset {
                user,
                reset_at: Some(1_760_000_000)
            }))
        );
        // An event written before auth-svc sent the time.
        assert_eq!(
            AccountEvent::parse("user.password_reset", &json!({"user_id": user})),
            Some(Ok(AccountEvent::PasswordReset {
                user,
                reset_at: None
            }))
        );
        for reset_at in [json!("soon"), json!(-5), json!(0)] {
            assert!(matches!(
                AccountEvent::parse(
                    "user.password_reset",
                    &json!({"user_id": user, "reset_at": reset_at})
                ),
                Some(Err(_))
            ));
        }
        assert_eq!(
            AccountEvent::parse("user.deleted", &json!({"user_id": user})),
            Some(Ok(AccountEvent::UserDeleted { user }))
        );
        assert!(matches!(
            AccountEvent::parse("user.deleted", &json!({})),
            Some(Err(_))
        ));
        assert_eq!(AccountEvent::parse("email.send", &both), None);
        assert!(matches!(
            AccountEvent::parse("device.registered", &json!({"user_id": user})),
            Some(Err(_))
        ));
        assert!(matches!(
            AccountEvent::parse("user.verified", &json!({"user_id": "nope"})),
            Some(Err(_))
        ));
    }

    #[tokio::test]
    async fn a_reloaded_token_is_presented_from_the_next_call() {
        use std::sync::Arc;

        use push_credentials::{ReloadSettings, ReloadableSecret, SecretReloader};
        use push_domain::{InMemoryStore, Messaging, RecordingNotifier, SystemClock};
        use push_message_svc::{AccountsApi, InternalToken};
        use push_proto::internal::v1::accounts_server::AccountsServer;
        use tokio_stream::wrappers::TcpListenerStream;

        const OLD: &str = "accounts-token-old-of-the-accounts-tests";
        const NEW: &str = "accounts-token-new-of-the-accounts-tests";
        // message-svc already accepts only the new token.
        let messaging = Arc::new(Messaging::new(
            InMemoryStore::default(),
            SystemClock,
            Arc::new(RecordingNotifier::default()),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(AccountsServer::with_interceptor(
                    AccountsApi::new(messaging),
                    InternalToken::accounts(Some(NEW.to_owned())),
                ))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );

        let directory = std::path::PathBuf::from("target")
            .join(format!("worker-accounts-reload-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("token");
        std::fs::write(&file, OLD).unwrap();
        let reloader = SecretReloader::new(Some(ReloadSettings {
            interval: Duration::from_secs(30),
            files: [("PUSH_ACCOUNTS_TOKEN", file.clone())]
                .into_iter()
                .collect(),
        }));
        let token: ReloadableSecret<MetadataValue<Ascii>> = reloader
            .watch(("PUSH_ACCOUNTS_TOKEN", OLD), None, |primary, _| {
                bearer(primary).map_err(|_| push_credentials::Rejected::Primary)
            })
            .unwrap();
        let accounts = Accounts::with_bearer(&url, token).unwrap();
        let event = |user: Uuid| AccountEvent::DeviceRegistered {
            user,
            device: Uuid::now_v7(),
        };
        let before = accounts.apply(event(Uuid::now_v7())).await;
        std::fs::write(&file, format!("{NEW}\n")).unwrap();
        reloader.poll();
        let after = accounts.apply(event(Uuid::now_v7())).await;
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(
            matches!(&before, Outcome::Failed { reason, .. } if reason.contains("Unauthenticated")),
            "{before:?}"
        );
        assert_eq!(after, Outcome::Done);
        assert!(!format!("{accounts:?}").contains(NEW));
    }

    #[test]
    fn permanent_refusals_are_poison_and_outages_are_retried() {
        assert!(matches!(
            outcome(&Status::permission_denied("not yours")),
            Outcome::Poison(_)
        ));
        assert!(matches!(
            outcome(&Status::invalid_argument("bad id")),
            Outcome::Poison(_)
        ));
        for status in [
            Status::unavailable("down"),
            Status::aborted("conflict"),
            Status::deadline_exceeded("slow"),
            Status::unknown("transport"),
            Status::unauthenticated("wrong token"),
        ] {
            assert!(
                matches!(
                    outcome(&status),
                    Outcome::Failed {
                        max_attempts: None,
                        ..
                    }
                ),
                "{status:?}"
            );
        }
    }
}
