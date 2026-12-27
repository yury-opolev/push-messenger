//! The gRPC services: `Messaging` for the gateway, `Accounts` for the worker and
//! `Directory` for auth-svc.

use std::sync::Arc;

use push_credentials::ReloadableSecret;
use push_domain::{
    AttachmentId, ClientMsgId, Clock, ConversationId, DeviceId, MAX_SYNC_BATCH, Messaging,
    Notifier, SendMessage, Store, UserId,
};
use push_proto::id_bytes;
use push_proto::internal::v1::{
    AccountAgent, AccountDevice, AccountUser, AccountsResponse, AckRequest, AckResponse,
    ActivityRequest, ActivityResponse, AnnouncePresenceRequest, AnnouncePresenceResponse,
    BootReply, BootRequest, CallDetachResponse, CallDeviceRequest, CallReply, CallRequest,
    DeleteRequest, EditRequest, IdentifyRequest, IdentifyResponse, ReadUpToRequest,
    ReadUpToResponse, RequestCall, SendRequest, SyncRequest, SyncResponse, VisibleUsersRequest,
    VisibleUsersResponse, accounts_server, directory_server, messaging_server,
};
use push_proto::v1::{CallSync, ErrorCode, SendAck};
use tonic::service::Interceptor;
use tonic::{Request, Response, Status};

use crate::attachments::{AttachmentSettings, delivers};
use crate::calls::CallsApi;
use crate::convert::{
    activity_state_from_wire, domain_error, from_micros, invalid, parse_id, send_ack,
    sendable_content_type,
};
use crate::presence::{self, OfflinePresence, PresenceStates};
use crate::requests;
use crate::sizes::{SYNC_BUDGET, oldest_within};
use crate::{agent_chats, correlation, disclosure};

mod accounts;
pub use accounts::AccountsApi;

/// The `Messaging` service: what the gateway calls for a connected device. The gateway
/// passes the user and device it verified.
pub struct MessagingApi<S, C, N> {
    pub(crate) messaging: Arc<Messaging<S, C, N>>,
    presence: Arc<dyn PresenceStates>,
    pub(crate) calls: Option<Arc<dyn CallsApi>>,
    pub(crate) attachments: Option<AttachmentSettings>,
}

impl<S, C, N> MessagingApi<S, C, N> {
    /// Without live presence: everyone reads offline. For tools and tests that do not
    /// track presence; the service uses [`Self::with_presence`].
    pub fn new(messaging: Arc<Messaging<S, C, N>>) -> Self {
        Self::with_presence(messaging, Arc::new(OfflinePresence))
    }

    /// With `presence` as the source of users' live state.
    pub fn with_presence(
        messaging: Arc<Messaging<S, C, N>>,
        presence: Arc<dyn PresenceStates>,
    ) -> Self {
        Self {
            messaging,
            presence,
            calls: None,
            attachments: None,
        }
    }

    /// With image attachments: `AttachmentLink` issues links signed with the settings'
    /// keys. Served only while the domain service has attachments enabled too.
    pub fn with_attachments(mut self, settings: AttachmentSettings) -> Self {
        self.attachments = Some(settings);
        self
    }

    /// With the call engine: `Identify` offers `CAPABILITY_CALLS` and the call RPCs run
    /// on `calls`. Without it they answer `FAILED_PRECONDITION` `NOT_AVAILABLE`.
    pub fn with_calls(mut self, calls: Arc<dyn CallsApi>) -> Self {
        self.calls = Some(calls);
        self
    }

    fn calls(&self) -> Result<&dyn CallsApi, Status> {
        self.calls.as_deref().ok_or_else(calls_not_available)
    }
}

#[tonic::async_trait]
impl<S, C, N> messaging_server::Messaging for MessagingApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn identify(
        &self,
        request: Request<IdentifyRequest>,
    ) -> Result<Response<IdentifyResponse>, Status> {
        let request = request.into_inner();
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        let device = parse_id(&request.device_id, "device_id", DeviceId)?;
        let issued_at = chrono::DateTime::from_timestamp(request.issued_at, 0)
            .ok_or_else(|| invalid("issued_at is out of range"))?;
        self.messaging
            .identify(device, user, issued_at)
            .await
            .map_err(domain_error)?;
        let identified = disclosure::identified(self, user).await?;
        Ok(Response::new(identified))
    }

    async fn send(&self, request: Request<SendRequest>) -> Result<Response<SendAck>, Status> {
        let (files_allowed, request) = (push_proto::files_allowed(&request), request.into_inner());
        let sender = parse_id(&request.user_id, "user_id", UserId)?;
        let device = parse_id(&request.device_id, "device_id", DeviceId)?;
        let send = request.send.ok_or_else(|| invalid("send is required"))?;
        let command = SendMessage {
            sender,
            device,
            conversation: parse_id(&send.conversation_id, "conversation_id", ConversationId)?,
            client_msg_id: parse_id(&send.client_msg_id, "client_msg_id", ClientMsgId)?,
            content_type: sendable_content_type(send.content_type())?,
            client_ts: send.client_ts.map(from_micros).transpose()?,
            correlation: correlation::from_send(&send)?,
            body: send.body,
            files_allowed,
            attachments: send
                .attachments
                .iter()
                .map(|reference| parse_id(&reference.attachment_id, "attachment_id", AttachmentId))
                .collect::<Result<_, _>>()?,
        };
        let receipt = agent_chats::send(&self.messaging, command).await?;
        Ok(Response::new(send_ack(&receipt)))
    }

    async fn sync(&self, request: Request<SyncRequest>) -> Result<Response<SyncResponse>, Status> {
        let request = request.into_inner();
        let device = parse_id(&request.device_id, "device_id", DeviceId)?;
        let limit = match request.limit {
            0 => MAX_SYNC_BATCH,
            limit => limit,
        };
        let batch = self
            .messaging
            .sync(device, limit)
            .await
            .map_err(domain_error)?;
        let delivered = delivers(&self.messaging, self.attachments.as_ref(), batch.entries);
        let (entries, cut) = oldest_within(delivered.await?, SYNC_BUDGET);
        Ok(Response::new(SyncResponse {
            entries,
            more: batch.more || cut,
        }))
    }

    async fn ack(&self, request: Request<AckRequest>) -> Result<Response<AckResponse>, Status> {
        let request = request.into_inner();
        let device = parse_id(&request.device_id, "device_id", DeviceId)?;
        let ack = request.ack.ok_or_else(|| invalid("ack is required"))?;
        let conversation = parse_id(&ack.conversation_id, "conversation_id", ConversationId)?;
        let moved = self
            .messaging
            .ack(device, conversation, ack.seq)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AckResponse { moved }))
    }

    async fn edit(&self, request: Request<EditRequest>) -> Result<Response<SendAck>, Status> {
        requests::edit(&self.messaging, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn delete(&self, request: Request<DeleteRequest>) -> Result<Response<SendAck>, Status> {
        requests::delete(&self.messaging, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn read_up_to(
        &self,
        request: Request<ReadUpToRequest>,
    ) -> Result<Response<ReadUpToResponse>, Status> {
        requests::read_up_to(&self.messaging, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn request(
        &self,
        request: Request<RequestCall>,
    ) -> Result<Response<push_proto::v1::Response>, Status> {
        requests::request(
            &self.messaging,
            self.presence.as_ref(),
            self.attachments.as_ref(),
            request.into_inner(),
        )
        .await
        .map(Response::new)
    }

    async fn activity(
        &self,
        request: Request<ActivityRequest>,
    ) -> Result<Response<ActivityResponse>, Status> {
        let request = request.into_inner();
        let sender = parse_id(&request.user_id, "user_id", UserId)?;
        // Checked like every device frame, though the activity is the user's.
        parse_id(&request.device_id, "device_id", DeviceId)?;
        let activity = request
            .activity
            .ok_or_else(|| invalid("activity is required"))?;
        let conversation = parse_id(&activity.conversation_id, "conversation_id", ConversationId)?;
        let state = activity_state_from_wire(activity.state())?;
        self.messaging
            .activity(sender, conversation, state, activity.label.as_deref())
            .await
            .map_err(domain_error)?;
        Ok(Response::new(ActivityResponse {}))
    }

    async fn announce_presence(
        &self,
        request: Request<AnnouncePresenceRequest>,
    ) -> Result<Response<AnnouncePresenceResponse>, Status> {
        let user = parse_id(&request.into_inner().user_id, "user_id", UserId)?;
        presence::announce(&self.messaging, self.presence.as_ref(), user)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AnnouncePresenceResponse {}))
    }

    async fn call(&self, request: Request<CallRequest>) -> Result<Response<CallReply>, Status> {
        self.calls()?
            .call(request.into_inner())
            .await
            .map(Response::new)
    }

    async fn call_attach(
        &self,
        request: Request<CallDeviceRequest>,
    ) -> Result<Response<CallSync>, Status> {
        self.calls()?
            .attach(request.into_inner())
            .await
            .map(Response::new)
    }

    async fn call_detach(
        &self,
        request: Request<CallDeviceRequest>,
    ) -> Result<Response<CallDetachResponse>, Status> {
        self.calls()?.detach(request.into_inner()).await?;
        Ok(Response::new(CallDetachResponse {}))
    }
}

/// The answer of the call RPCs while calls are disabled (the default).
fn calls_not_available() -> Status {
    push_proto::error_status(
        tonic::Code::FailedPrecondition,
        push_proto::v1::Error {
            code: ErrorCode::NotAvailable.into(),
            message: "calls are not available".to_owned(),
            retryable: false,
            ..push_proto::v1::Error::default()
        },
    )
}

/// The `Accounts` service: auth-svc's user and device events, relayed by the worker. Every
/// call is idempotent and any order of calls ends in the same state (see
/// [`Messaging::device_registered`] and [`Messaging::device_revoked`]).
#[tonic::async_trait]
impl<S, C, N> accounts_server::Accounts for AccountsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn boot(&self, _: Request<BootRequest>) -> Result<Response<BootReply>, Status> {
        Ok(Response::new(BootReply {
            boot_id: id_bytes(self.boot_id),
        }))
    }

    async fn agent_enrolled(
        &self,
        request: Request<AccountAgent>,
    ) -> Result<Response<AccountsResponse>, Status> {
        let request = request.into_inner();
        let agent = parse_id(&request.user_id, "user_id", UserId)?;
        let owner = parse_id(&request.owner_user_id, "owner_user_id", UserId)?;
        self.messaging
            .enroll_agent(owner, agent)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }

    async fn user_verified(
        &self,
        request: Request<AccountUser>,
    ) -> Result<Response<AccountsResponse>, Status> {
        let user = parse_id(&request.into_inner().user_id, "user_id", UserId)?;
        self.messaging
            .register_user(user)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }

    async fn device_registered(
        &self,
        request: Request<AccountDevice>,
    ) -> Result<Response<AccountsResponse>, Status> {
        let request = request.into_inner();
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        let device = parse_id(&request.device_id, "device_id", DeviceId)?;
        self.messaging
            .device_registered(device, user)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }

    async fn device_revoked(
        &self,
        request: Request<AccountDevice>,
    ) -> Result<Response<AccountsResponse>, Status> {
        let request = request.into_inner();
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        let device = parse_id(&request.device_id, "device_id", DeviceId)?;
        self.messaging
            .device_revoked(device, user)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }

    async fn password_reset(
        &self,
        request: Request<AccountUser>,
    ) -> Result<Response<AccountsResponse>, Status> {
        let request = request.into_inner();
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        // 0: an outbox row written before auth-svc sent the time; message-svc's clock then.
        let reset_at = match request.reset_at {
            0 => None,
            seconds if seconds > 0 => Some(
                chrono::DateTime::from_timestamp(seconds, 0)
                    .ok_or_else(|| invalid("reset_at is out of range"))?,
            ),
            _ => return Err(invalid("reset_at is out of range")),
        };
        self.messaging
            .password_reset(user, reset_at)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }

    async fn user_deleted(
        &self,
        request: Request<AccountUser>,
    ) -> Result<Response<AccountsResponse>, Status> {
        let user = parse_id(&request.into_inner().user_id, "user_id", UserId)?;
        self.messaging
            .user_deleted(user)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(AccountsResponse {}))
    }
}

/// The `Directory` service: whose profiles a user may see, for auth-svc's
/// `GET /v1/users?ids=…` (see [`Messaging::visible_users`]).
pub struct DirectoryApi<S, C, N> {
    messaging: Arc<Messaging<S, C, N>>,
}

impl<S, C, N> DirectoryApi<S, C, N> {
    pub fn new(messaging: Arc<Messaging<S, C, N>>) -> Self {
        Self { messaging }
    }
}

/// Most user ids one `VisibleUsers` call may ask about.
pub const MAX_VISIBLE_USERS: usize = 100;

#[tonic::async_trait]
impl<S, C, N> directory_server::Directory for DirectoryApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn visible_users(
        &self,
        request: Request<VisibleUsersRequest>,
    ) -> Result<Response<VisibleUsersResponse>, Status> {
        let request = request.into_inner();
        let user = parse_id(&request.user_id, "user_id", UserId)?;
        if request.user_ids.len() > MAX_VISIBLE_USERS {
            return Err(invalid(format!(
                "user_ids: at most {MAX_VISIBLE_USERS} ids"
            )));
        }
        let candidates = request
            .user_ids
            .iter()
            .map(|id| parse_id(id, "user_ids", UserId))
            .collect::<Result<Vec<_>, _>>()?;
        let visible = self
            .messaging
            .visible_users(user, &candidates)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(VisibleUsersResponse {
            user_ids: visible.iter().map(|user| id_bytes(user.0)).collect(),
        }))
    }
}

/// Guards an internal service: a call passes only with its shared internal token in its
/// metadata, `authorization: Bearer <token>`, compared in constant time. Each service
/// has a token of its own, given only to its caller: the worker's for `Accounts`,
/// auth-svc's for `Directory` and `Templates`, the gateway's for `Messaging`. So the
/// gateway cannot register devices, read relationships or review templates, and nobody
/// but the gateway can act as a user, even though they can all reach message-svc. Without
/// a configured token every call is refused.
///
/// The tokens are read at every call, so a pair reloaded from its files
/// (`PUSH_SECRET_RELOAD`) is checked from the next call on.
#[derive(Clone)]
pub struct InternalToken {
    /// The accepted tokens; none: the API is off.
    tokens: Option<ReloadableSecret<InternalTokens>>,
    /// The API it guards, for the security log.
    api: &'static str,
    /// Why every call is refused without a configured token.
    off: &'static str,
    /// Why a call without the right token is refused.
    refused: &'static str,
}

/// The tokens an internal API accepts: its primary and, while a rotation overlaps, a
/// second one.
#[derive(Clone)]
pub struct InternalTokens {
    primary: Arc<str>,
    secondary: Option<Arc<str>>,
}

impl InternalTokens {
    pub fn new(primary: &str, secondary: Option<&str>) -> Self {
        Self {
            primary: Arc::from(primary),
            secondary: secondary.map(Arc::from),
        }
    }

    /// Checks both tokens without stopping at the first match.
    pub(crate) fn accept(&self, presented: &str) -> bool {
        let primary = same(presented.as_bytes(), self.primary.as_bytes());
        let secondary = self
            .secondary
            .as_deref()
            .is_some_and(|secondary| same(presented.as_bytes(), secondary.as_bytes()));
        primary | secondary
    }
}

impl std::fmt::Debug for InternalTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InternalTokens")
            .field("primary", &"<redacted>")
            .field("secondary", &self.secondary.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl InternalToken {
    fn guard(
        expected: Option<String>,
        api: &'static str,
        off: &'static str,
        refused: &'static str,
    ) -> Self {
        Self {
            tokens: expected
                .map(|token| ReloadableSecret::fixed(InternalTokens::new(&token, None))),
            api,
            off,
            refused,
        }
    }

    /// The worker's token for `Accounts` (`PUSH_ACCOUNTS_TOKEN`).
    pub fn accounts(expected: Option<String>) -> Self {
        Self::guard(
            expected,
            "Accounts",
            "the Accounts API is off: PUSH_ACCOUNTS_TOKEN is not set",
            "the Accounts API needs the internal token",
        )
    }

    /// auth-svc's token for `Directory` and `Templates` (`PUSH_DIRECTORY_TOKEN`).
    pub fn directory(expected: Option<String>) -> Self {
        Self::guard(
            expected,
            "Directory",
            "the Directory API is off: PUSH_DIRECTORY_TOKEN is not set",
            "the Directory API needs the internal token",
        )
    }

    /// The gateway's token for `Messaging` (`PUSH_MESSAGING_TOKEN`): `Messaging` trusts
    /// the user and device ids it is given, so only the gateway, which checked the access
    /// token, may call it.
    pub fn messaging(expected: Option<String>) -> Self {
        Self::guard(
            expected,
            "Messaging",
            "the Messaging API is off: PUSH_MESSAGING_TOKEN is not set",
            "the Messaging API needs the internal token",
        )
    }

    /// Also accepts `secondary` while a secret rotation overlaps. It does nothing for an
    /// API without a primary token, which stays off.
    pub fn with_secondary(mut self, secondary: Option<String>) -> Self {
        if let Some(tokens) = &self.tokens {
            let primary = Arc::clone(&tokens.current().primary);
            self.tokens = Some(ReloadableSecret::fixed(InternalTokens {
                primary,
                secondary: secondary.map(Arc::from),
            }));
        }
        self
    }

    /// Accepts the current value of `tokens` at every call instead, so a reloaded pair
    /// applies at once. It does nothing for an API without a primary token, which stays
    /// off.
    pub fn with_tokens(mut self, tokens: ReloadableSecret<InternalTokens>) -> Self {
        if self.tokens.is_some() {
            self.tokens = Some(tokens);
        }
        self
    }
}

impl std::fmt::Debug for InternalToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InternalToken")
            .field("tokens", &self.tokens.as_ref().map(|_| "<redacted>"))
            .field("api", &self.api)
            .field("off", &self.off)
            .finish()
    }
}

impl Interceptor for InternalToken {
    fn call(&mut self, request: Request<()>) -> Result<Request<()>, Status> {
        let Some(tokens) = &self.tokens else {
            return Err(Status::unauthenticated(self.off));
        };
        let presented = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "));
        match presented {
            Some(token) if tokens.current().accept(token) => Ok(request),
            _ => {
                // A caller inside the cluster without the right token: a misconfiguration
                // or a compromised pod. Never the token itself.
                let peer = request.remote_addr().map(tracing::field::display);
                tracing::warn!(
                    target: "security",
                    event = "internal.token.refused",
                    api = self.api,
                    token_presented = presented.is_some(),
                    peer,
                    "an internal API call was refused"
                );
                Err(Status::unauthenticated(self.refused))
            }
        }
    }
}

/// Compares in time that depends only on the lengths, never on where the bytes differ.
fn same(presented: &[u8], expected: &[u8]) -> bool {
    presented.len() == expected.len()
        && presented
            .iter()
            .zip(expected)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use push_credentials::SecretReloader;
    use push_domain::{
        ContactState, Event, InMemoryStore, KickReason, RecordingNotifier, SystemClock,
    };
    use push_proto::internal::v1::accounts_server::Accounts as AccountsRpc;
    use push_proto::internal::v1::directory_server::Directory as DirectoryRpc;
    use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
    use push_proto::v1::{
        Ack, ContactAccept, ContactRequest, ErrorCode, OpenDirect, Send, request, response,
    };
    use push_proto::{error_from_status, id};
    use tonic::Code;

    use super::*;
    use push_proto::v1::ContentType;

    type Api = MessagingApi<InMemoryStore, SystemClock, Arc<RecordingNotifier>>;
    type Accounts = AccountsApi<InMemoryStore, SystemClock, Arc<RecordingNotifier>>;
    type Directory = DirectoryApi<InMemoryStore, SystemClock, Arc<RecordingNotifier>>;

    struct World {
        api: Api,
        accounts: Accounts,
        directory: Directory,
        messaging: Arc<Messaging<InMemoryStore, SystemClock, Arc<RecordingNotifier>>>,
        notifier: Arc<RecordingNotifier>,
    }

    fn world() -> World {
        let notifier = Arc::new(RecordingNotifier::default());
        let messaging = Arc::new(Messaging::new(
            InMemoryStore::default(),
            SystemClock,
            Arc::clone(&notifier),
        ));
        World {
            api: MessagingApi::new(Arc::clone(&messaging)),
            accounts: AccountsApi::new(Arc::clone(&messaging)),
            directory: DirectoryApi::new(Arc::clone(&messaging)),
            messaging,
            notifier,
        }
    }

    /// A user with one device.
    struct Person {
        user: UserId,
        device: DeviceId,
    }

    /// A user with one device, relayed as the worker relays them.
    async fn person(world: &World) -> Person {
        let person = Person {
            user: UserId::new(),
            device: DeviceId::new(),
        };
        world
            .accounts
            .device_registered(account_device(person.user, person.device))
            .await
            .unwrap();
        person
    }

    /// Alice and Bob as contacts with a direct conversation, through request frames.
    async fn chat(world: &World) -> (Person, Person, ConversationId) {
        let (alice, bob) = (person(world).await, person(world).await);
        let call = |from: &Person, body: request::Body| {
            Request::new(RequestCall {
                user_id: id_bytes(from.user.0),
                request: Some(push_proto::v1::Request {
                    request_id: 1,
                    body: Some(body),
                }),
                ..Default::default()
            })
        };
        let ask = request::Body::ContactRequest(ContactRequest {
            user_id: id_bytes(bob.user.0),
        });
        world.api.request(call(&alice, ask)).await.unwrap();
        let accept = request::Body::ContactAccept(ContactAccept {
            user_id: id_bytes(alice.user.0),
        });
        world.api.request(call(&bob, accept)).await.unwrap();
        let open = request::Body::OpenDirect(OpenDirect {
            peer_user_id: id_bytes(bob.user.0),
        });
        let opened = world.api.request(call(&alice, open)).await.unwrap();
        let Some(response::Body::DirectOpened(opened)) = opened.into_inner().body else {
            panic!("not an opened conversation");
        };
        let conversation = ConversationId(id(&opened.conversation_id).unwrap());
        (alice, bob, conversation)
    }

    fn send_request(from: &Person, conversation: ConversationId, body: &str) -> SendRequest {
        SendRequest {
            user_id: id_bytes(from.user.0),
            device_id: id_bytes(from.device.0),
            send: Some(Send {
                client_msg_id: id_bytes(ClientMsgId::new().0),
                conversation_id: id_bytes(conversation.0),
                content_type: ContentType::Text.into(),
                body: body.as_bytes().to_vec(),
                ..Default::default()
            }),
        }
    }

    async fn sync(world: &World, device: DeviceId, limit: u32) -> SyncResponse {
        world
            .api
            .sync(Request::new(SyncRequest {
                device_id: id_bytes(device.0),
                limit,
            }))
            .await
            .unwrap()
            .into_inner()
    }

    #[tokio::test]
    async fn a_sent_message_is_synced_and_acked() {
        let world = world();
        let (alice, bob, conversation) = chat(&world).await;
        world.notifier.take();

        let request = send_request(&alice, conversation, "hello");
        let client_msg_id = request.send.as_ref().unwrap().client_msg_id.clone();
        let sent = world
            .api
            .send(Request::new(request))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(sent.client_msg_id, client_msg_id);
        assert_eq!(sent.seq, 1);
        let mut rung = Vec::new();
        for event in world.notifier.take() {
            if let Event::EntriesAvailable { users } = event {
                rung.extend(users);
            }
        }
        rung.sort();
        let mut members = vec![alice.user, bob.user];
        members.sort();
        assert_eq!(rung, members);

        let batch = sync(&world, bob.device, 0).await;
        assert_eq!(batch.entries.len(), 1);
        assert!(!batch.more);
        let entry = &batch.entries[0];
        assert_eq!(entry.seq, 1);
        assert_eq!(entry.message_id, sent.message_id);
        assert_eq!(entry.sender_id, id_bytes(alice.user.0));
        assert_eq!(entry.body.as_deref(), Some(b"hello".as_slice()));

        let acked = world
            .api
            .ack(Request::new(AckRequest {
                device_id: id_bytes(bob.device.0),
                ack: Some(Ack {
                    conversation_id: id_bytes(conversation.0),
                    seq: 1,
                }),
            }))
            .await
            .unwrap()
            .into_inner();
        assert!(acked.moved);
        assert!(sync(&world, bob.device, 0).await.entries.is_empty());
    }

    #[tokio::test]
    async fn a_sync_limit_of_zero_means_the_largest_batch() {
        let world = world();
        let (alice, bob, conversation) = chat(&world).await;
        for body in ["one", "two"] {
            let request = send_request(&alice, conversation, body);
            world.api.send(Request::new(request)).await.unwrap();
        }
        assert_eq!(sync(&world, bob.device, 0).await.entries.len(), 2);
        let first = sync(&world, bob.device, 1).await;
        assert_eq!(first.entries.len(), 1);
        assert!(first.more);
    }

    #[tokio::test]
    async fn identify_refuses_a_device_of_another_user() {
        let world = world();
        let (alice, bob) = (person(&world).await, person(&world).await);
        let own = world
            .api
            .identify(Request::new(IdentifyRequest {
                user_id: id_bytes(alice.user.0),
                device_id: id_bytes(alice.device.0),
                issued_at: now(),
            }))
            .await;
        assert!(own.is_ok());
        let status = world
            .api
            .identify(Request::new(IdentifyRequest {
                user_id: id_bytes(alice.user.0),
                device_id: id_bytes(bob.device.0),
                issued_at: now(),
            }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::PermissionDenied);
        assert_eq!(error_from_status(&status).code(), ErrorCode::UnknownDevice);
    }

    #[tokio::test]
    async fn a_send_to_an_unknown_conversation_is_not_found() {
        let world = world();
        let alice = person(&world).await;
        let request = send_request(&alice, ConversationId::new(), "hello");
        let status = world.api.send(Request::new(request)).await.unwrap_err();
        assert_eq!(status.code(), Code::NotFound);
        assert_eq!(
            error_from_status(&status).code(),
            ErrorCode::ConversationNotFound
        );
    }

    #[tokio::test]
    async fn malformed_sends_are_invalid() {
        let world = world();
        let (alice, _bob, conversation) = chat(&world).await;

        let mut short_id = send_request(&alice, conversation, "hello");
        short_id.send.as_mut().unwrap().conversation_id = vec![1, 2, 3];
        let empty = send_request(&alice, conversation, "");
        let missing = SendRequest {
            send: None,
            ..send_request(&alice, conversation, "hello")
        };
        for request in [short_id, empty, missing] {
            let status = world.api.send(Request::new(request)).await.unwrap_err();
            assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
            assert_eq!(error_from_status(&status).code(), ErrorCode::Invalid);
        }
        for content_type in [ContentType::SystemEvent, ContentType::Unspecified] {
            let mut request = send_request(&alice, conversation, "hello");
            request.send.as_mut().unwrap().content_type = content_type.into();
            let status = world.api.send(Request::new(request)).await.unwrap_err();
            assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
            let error = error_from_status(&status);
            assert_eq!(error.code(), ErrorCode::Invalid);
            assert_eq!(error.message, "this content type cannot be sent");
        }
    }

    /// The error a call answered with, which must be `INVALID_ARGUMENT` naming `field`.
    fn assert_invalid(status: Status, field: &str) {
        assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
        let error = error_from_status(&status);
        assert_eq!(error.code(), ErrorCode::Invalid);
        assert!(!error.retryable);
        assert!(error.message.starts_with(field), "{}", error.message);
    }

    #[tokio::test]
    async fn malformed_ids_on_identify_sync_and_ack_are_invalid() {
        let world = world();
        let (_alice, bob, conversation) = chat(&world).await;
        let short = vec![1, 2, 3];

        let identify = |user_id: Vec<u8>, device_id: Vec<u8>| {
            Request::new(IdentifyRequest {
                user_id,
                device_id,
                issued_at: now(),
            })
        };
        let status = world
            .api
            .identify(identify(short.clone(), id_bytes(bob.device.0)))
            .await
            .unwrap_err();
        assert_invalid(status, "user_id");
        let status = world
            .api
            .identify(identify(id_bytes(bob.user.0), Vec::new()))
            .await
            .unwrap_err();
        assert_invalid(status, "device_id");

        let status = world
            .api
            .sync(Request::new(SyncRequest {
                device_id: short.clone(),
                limit: 0,
            }))
            .await
            .unwrap_err();
        assert_invalid(status, "device_id");

        let ack = |device_id: Vec<u8>, conversation_id: Vec<u8>| {
            Request::new(AckRequest {
                device_id,
                ack: Some(Ack {
                    conversation_id,
                    seq: 0,
                }),
            })
        };
        let status = world
            .api
            .ack(ack(short.clone(), id_bytes(conversation.0)))
            .await
            .unwrap_err();
        assert_invalid(status, "device_id");
        let status = world
            .api
            .ack(ack(id_bytes(bob.device.0), short))
            .await
            .unwrap_err();
        assert_invalid(status, "conversation_id");
        let status = world
            .api
            .ack(Request::new(AckRequest {
                device_id: id_bytes(bob.device.0),
                ack: None,
            }))
            .await
            .unwrap_err();
        assert_invalid(status, "ack");
    }

    const APPROVAL: &str = r#"{"tpl":"agent.approval@1","params":{"title":"Deploy v2","details":"Ship it?"},"fallback":"Deploy v2?"}"#;

    /// A person and their agent, enrolled as the worker relays it, in a direct
    /// conversation, with the built-in templates seeded.
    async fn agent_chat(world: &World) -> (Person, Person, ConversationId) {
        world.messaging.seed_builtin_templates().await.unwrap();
        let (owner, agent) = (person(world).await, person(world).await);
        world
            .accounts
            .agent_enrolled(Request::new(AccountAgent {
                user_id: id_bytes(agent.user.0),
                owner_user_id: id_bytes(owner.user.0),
            }))
            .await
            .unwrap();
        let open = Request::new(RequestCall {
            user_id: id_bytes(owner.user.0),
            request: Some(push_proto::v1::Request {
                request_id: 1,
                body: Some(request::Body::OpenDirect(OpenDirect {
                    peer_user_id: id_bytes(agent.user.0),
                })),
            }),
            ..Default::default()
        });
        let Some(response::Body::DirectOpened(opened)) =
            world.api.request(open).await.unwrap().into_inner().body
        else {
            panic!("not an opened conversation");
        };
        let conversation = ConversationId(id(&opened.conversation_id).unwrap());
        (owner, agent, conversation)
    }

    fn send_of(
        from: &Person,
        conversation: ConversationId,
        content_type: ContentType,
        body: &str,
    ) -> Request<SendRequest> {
        let mut request = send_request(from, conversation, body);
        request.send.as_mut().unwrap().content_type = content_type.into();
        Request::new(request)
    }

    #[tokio::test]
    async fn cards_and_answers_are_sent_and_synced() {
        let world = world();
        let (owner, agent, conversation) = agent_chat(&world).await;

        let card = world
            .api
            .send(send_of(&agent, conversation, ContentType::Rich, APPROVAL))
            .await
            .unwrap()
            .into_inner();
        let card_id = id(&card.message_id).unwrap();
        let answer =
            format!(r#"{{"card":"{card_id}","values":["approve"],"fallback":"Approved"}}"#);
        let reply = world
            .api
            .send(send_of(&owner, conversation, ContentType::Answer, &answer))
            .await
            .unwrap()
            .into_inner();

        let entries = sync(&world, owner.device, 0).await.entries;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].content_type(), ContentType::Rich);
        assert_eq!(entries[0].answer_seq, Some(reply.seq));
        assert_eq!(entries[0].body.as_deref(), Some(APPROVAL.as_bytes()));
        assert_eq!(entries[1].content_type(), ContentType::Answer);
        assert_eq!(entries[1].target_seq, Some(card.seq));

        let status = world
            .api
            .send(send_of(&owner, conversation, ContentType::Answer, &answer))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(error_from_status(&status).code(), ErrorCode::Rejected);
    }

    #[tokio::test]
    async fn cards_that_break_the_template_rules_are_invalid() {
        let world = world();
        let (owner, agent, conversation) = agent_chat(&world).await;
        let unapproved = r#"{"tpl":"acme.unknown@1","params":{},"fallback":"A card"}"#;

        for (from, body) in [(&owner, APPROVAL), (&agent, unapproved)] {
            let status = world
                .api
                .send(send_of(from, conversation, ContentType::Rich, body))
                .await
                .unwrap_err();
            assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
            assert_eq!(error_from_status(&status).code(), ErrorCode::Invalid);
        }
        assert!(sync(&world, owner.device, 0).await.entries.is_empty());
    }

    #[tokio::test]
    async fn a_sync_without_an_ack_returns_the_same_entries() {
        let world = world();
        let (alice, bob, conversation) = chat(&world).await;
        for body in ["one", "two"] {
            let request = send_request(&alice, conversation, body);
            world.api.send(Request::new(request)).await.unwrap();
        }
        let first = sync(&world, bob.device, 0).await;
        assert_eq!(first.entries.len(), 2);
        assert_eq!(sync(&world, bob.device, 0).await, first);
    }

    fn account_device(user: UserId, device: DeviceId) -> Request<AccountDevice> {
        Request::new(AccountDevice {
            user_id: id_bytes(user.0),
            device_id: id_bytes(device.0),
        })
    }

    /// Seconds since the Unix epoch, as an access token's `iat`.
    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    async fn identify(world: &World, user: UserId, device: DeviceId) -> Result<(), Code> {
        identify_at(world, user, device, now()).await
    }

    /// Identify with a token issued at `issued_at` (seconds); the client error code of a
    /// refusal.
    async fn identify_at(
        world: &World,
        user: UserId,
        device: DeviceId,
        issued_at: i64,
    ) -> Result<(), Code> {
        world
            .api
            .identify(Request::new(IdentifyRequest {
                user_id: id_bytes(user.0),
                device_id: id_bytes(device.0),
                issued_at,
            }))
            .await
            .map(|_| ())
            .map_err(|status| status.code())
    }

    #[tokio::test]
    async fn relayed_account_events_register_and_revoke_devices_in_any_order() {
        let world = world();
        let (user, phone, tablet) = (UserId::new(), DeviceId::new(), DeviceId::new());
        let verified = AccountUser {
            user_id: id_bytes(user.0),
            reset_at: 0,
        };
        world
            .accounts
            .user_verified(Request::new(verified.clone()))
            .await
            .unwrap();
        world
            .accounts
            .user_verified(Request::new(verified))
            .await
            .unwrap();
        for _ in 0..2 {
            world
                .accounts
                .device_registered(account_device(user, phone))
                .await
                .unwrap();
        }
        assert_eq!(identify(&world, user, phone).await, Ok(()));
        // A device not relayed yet is worth retrying, unlike a revoked one.
        let status = world
            .api
            .identify(Request::new(IdentifyRequest {
                user_id: id_bytes(user.0),
                device_id: id_bytes(tablet.0),
                issued_at: now(),
            }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::Unavailable);
        let error = error_from_status(&status);
        assert_eq!(error.code(), ErrorCode::DeviceNotReady);
        assert!(error.retryable);

        // The revocation of the tablet overtakes its registration.
        world
            .accounts
            .device_revoked(account_device(user, tablet))
            .await
            .unwrap();
        world
            .accounts
            .device_registered(account_device(user, tablet))
            .await
            .unwrap();
        assert_eq!(
            identify(&world, user, tablet).await,
            Err(Code::PermissionDenied)
        );
        world.notifier.take();
        // auth-svc reset the password a minute before the worker relayed it.
        let reset_at = now() - 60;
        let reset = AccountUser {
            user_id: id_bytes(user.0),
            reset_at,
        };
        world
            .accounts
            .password_reset(Request::new(reset.clone()))
            .await
            .unwrap();
        // The phone is kicked, to sign in again; the revoked tablet is not active. The kick
        // carries auth-svc's time of the reset.
        assert_eq!(
            world.notifier.take(),
            [Event::Kick {
                devices: vec![phone],
                reason: KickReason::PasswordReset {
                    reset_at: chrono::DateTime::from_timestamp(reset_at, 0).unwrap(),
                },
            }]
        );
        // Tokens issued until the reset's second sign in no more. The phone stays
        // registered, and a token from after the reset passes, even one issued before the
        // relay.
        let status = world
            .api
            .identify(Request::new(IdentifyRequest {
                user_id: id_bytes(user.0),
                device_id: id_bytes(phone.0),
                issued_at: reset_at,
            }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::Unauthenticated);
        let error = error_from_status(&status);
        assert_eq!(error.code(), ErrorCode::PasswordChanged);
        assert!(!error.retryable);
        assert_eq!(identify_at(&world, user, phone, reset_at + 1).await, Ok(()));

        // A redelivered event changes nothing for the session that signed in after it.
        world
            .accounts
            .password_reset(Request::new(reset))
            .await
            .unwrap();
        assert_eq!(identify_at(&world, user, phone, reset_at + 1).await, Ok(()));

        // An event from before auth-svc sent the time takes message-svc's clock.
        world
            .accounts
            .password_reset(Request::new(AccountUser {
                user_id: id_bytes(user.0),
                reset_at: 0,
            }))
            .await
            .unwrap();
        assert_eq!(
            identify_at(&world, user, phone, now() - 1).await,
            Err(Code::Unauthenticated)
        );
        let status = world
            .accounts
            .password_reset(Request::new(AccountUser {
                user_id: id_bytes(user.0),
                reset_at: -1,
            }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument);
    }

    #[tokio::test]
    async fn relayed_events_that_can_never_succeed_are_refused_for_good() {
        let world = world();
        let alice = person(&world).await;
        let status = world
            .accounts
            .device_registered(account_device(UserId::new(), alice.device))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::PermissionDenied);
        assert!(!error_from_status(&status).retryable);

        let malformed = AccountDevice {
            user_id: vec![1, 2, 3],
            device_id: id_bytes(alice.device.0),
        };
        let status = world
            .accounts
            .device_revoked(Request::new(malformed))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(identify(&world, alice.user, alice.device).await, Ok(()));
    }

    fn with_authorization(value: &str) -> Request<()> {
        let mut request = Request::new(());
        request
            .metadata_mut()
            .insert("authorization", value.parse().unwrap());
        request
    }

    #[test]
    fn accounts_calls_pass_only_with_the_internal_token() {
        let token = "a".repeat(32);
        let mut guard = InternalToken::accounts(Some(token.clone()));
        assert!(
            guard
                .call(with_authorization(&format!("Bearer {token}")))
                .is_ok()
        );
        for refused in [
            Request::new(()),
            with_authorization(&token),
            with_authorization(&format!("Bearer {}", "b".repeat(32))),
            with_authorization(&format!("Basic {token}")),
            with_authorization("Bearer "),
        ] {
            let status = guard.call(refused).unwrap_err();
            assert_eq!(status.code(), Code::Unauthenticated);
            assert!(!status.message().contains(&token));
        }
        let mut off = InternalToken::accounts(None);
        let status = off
            .call(with_authorization(&format!("Bearer {token}")))
            .unwrap_err();
        assert_eq!(status.code(), Code::Unauthenticated);
        assert!(!format!("{guard:?}").contains(&token));
    }

    #[tokio::test]
    async fn the_directory_answers_who_shares_a_contact_or_a_conversation() {
        let world = world();
        let (alice, bob, _chat) = chat(&world).await;
        let stranger = person(&world).await;
        let ask = |user: &Person, user_ids: Vec<Vec<u8>>| {
            Request::new(VisibleUsersRequest {
                user_id: id_bytes(user.user.0),
                user_ids,
            })
        };
        let candidates = vec![
            id_bytes(stranger.user.0),
            id_bytes(bob.user.0),
            id_bytes(alice.user.0),
        ];
        let visible = world
            .directory
            .visible_users(ask(&alice, candidates))
            .await
            .unwrap()
            .into_inner()
            .user_ids;
        let mut expected = vec![id_bytes(alice.user.0), id_bytes(bob.user.0)];
        expected.sort();
        assert_eq!(visible, expected);

        // A request that waits shows the person it was sent to.
        let asked = world
            .messaging
            .contact_request(alice.user, stranger.user)
            .await;
        assert_eq!(asked, Ok(ContactState::RequestedOut));
        let visible = world
            .directory
            .visible_users(ask(&alice, vec![id_bytes(stranger.user.0)]))
            .await
            .unwrap()
            .into_inner()
            .user_ids;
        assert_eq!(visible, [id_bytes(stranger.user.0)]);

        let status = world
            .directory
            .visible_users(ask(&alice, vec![vec![1, 2, 3]]))
            .await
            .unwrap_err();
        assert_invalid(status, "user_ids");
        // Malformed ids would fail the parse; the limit must be checked first.
        let too_many = vec![vec![1, 2, 3]; MAX_VISIBLE_USERS + 1];
        let status = world
            .directory
            .visible_users(ask(&alice, too_many))
            .await
            .unwrap_err();
        assert_invalid(status.clone(), "user_ids");
        assert!(
            error_from_status(&status).message.contains("at most 100"),
            "{status:?}"
        );
    }

    #[test]
    fn the_messaging_api_takes_only_the_gateways_token() {
        let (messaging_token, accounts_token) = ("m".repeat(32), "a".repeat(32));
        let mut messaging = InternalToken::messaging(Some(messaging_token.clone()));
        let bearer = |token: &str| with_authorization(&format!("Bearer {token}"));
        assert!(messaging.call(bearer(&messaging_token)).is_ok());
        let status = messaging.call(bearer(&accounts_token)).unwrap_err();
        assert_eq!(status.code(), Code::Unauthenticated);
        assert_eq!(
            status.message(),
            "the Messaging API needs the internal token"
        );
        assert!(messaging.call(Request::new(())).is_err());
        let status = InternalToken::messaging(None)
            .call(bearer(&messaging_token))
            .unwrap_err();
        assert_eq!(
            status.message(),
            "the Messaging API is off: PUSH_MESSAGING_TOKEN is not set"
        );
    }

    #[test]
    fn each_internal_api_has_a_token_of_its_own() {
        let (directory_token, accounts_token) = ("d".repeat(32), "a".repeat(32));
        let mut directory = InternalToken::directory(Some(directory_token.clone()));
        let bearer = |token: &str| with_authorization(&format!("Bearer {token}"));
        assert!(directory.call(bearer(&directory_token)).is_ok());
        let status = directory.call(bearer(&accounts_token)).unwrap_err();
        assert_eq!(status.code(), Code::Unauthenticated);
        assert_eq!(
            status.message(),
            "the Directory API needs the internal token"
        );
        let mut accounts = InternalToken::accounts(Some(accounts_token));
        assert!(accounts.call(bearer(&directory_token)).is_err());
        let status = InternalToken::directory(None)
            .call(bearer(&directory_token))
            .unwrap_err();
        assert_eq!(
            status.message(),
            "the Directory API is off: PUSH_DIRECTORY_TOKEN is not set"
        );
        assert!(!format!("{directory:?}").contains(&directory_token));
    }

    #[test]
    fn each_api_accepts_its_primary_and_secondary_and_refuses_other_apis_tokens() {
        let token = |letter: &str| letter.repeat(32);
        let bearer = |token: &str| with_authorization(&format!("Bearer {token}"));
        let guards = [
            (
                "a",
                "A",
                InternalToken::accounts(Some(token("a"))).with_secondary(Some(token("A"))),
            ),
            (
                "d",
                "D",
                InternalToken::directory(Some(token("d"))).with_secondary(Some(token("D"))),
            ),
            (
                "m",
                "M",
                InternalToken::messaging(Some(token("m"))).with_secondary(Some(token("M"))),
            ),
        ];
        let letters = ["a", "A", "d", "D", "m", "M"];
        for (primary, secondary, mut guard) in guards {
            for letter in letters {
                let admitted = guard.call(bearer(&token(letter))).is_ok();
                assert_eq!(
                    admitted,
                    letter == primary || letter == secondary,
                    "guard for {primary}: presented {letter}"
                );
            }
            let debug = format!("{guard:?}");
            assert!(!debug.contains(&token(secondary)) && !debug.contains(&token(primary)));
        }
        let mut off = InternalToken::accounts(None).with_secondary(Some(token("A")));
        assert!(off.call(bearer(&token("A"))).is_err());
    }

    #[test]
    fn a_reloaded_pair_is_checked_at_the_next_call() {
        let token = |letter: &str| letter.repeat(32);
        let bearer = |token: &str| with_authorization(&format!("Bearer {token}"));
        let pair = ReloadableSecret::fixed(InternalTokens::new(&token("a"), None));
        let mut guard = InternalToken::accounts(Some(token("a"))).with_tokens(pair.clone());
        assert!(guard.call(bearer(&token("a"))).is_ok());
        assert!(guard.call(bearer(&token("b"))).is_err());

        let directory = std::path::PathBuf::from("target")
            .join(format!("message-internal-reload-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let (primary, secondary) = (directory.join("primary"), directory.join("secondary"));
        std::fs::write(&primary, token("a")).unwrap();
        std::fs::write(&secondary, token("b")).unwrap();
        let reloader = SecretReloader::new(Some(push_credentials::ReloadSettings {
            interval: std::time::Duration::from_secs(30),
            files: [
                ("PUSH_ACCOUNTS_TOKEN", primary.clone()),
                ("PUSH_ACCOUNTS_TOKEN_SECONDARY", secondary.clone()),
            ]
            .into_iter()
            .collect(),
        }));
        let pair = reloader
            .watch(
                ("PUSH_ACCOUNTS_TOKEN", &token("a")),
                Some(("PUSH_ACCOUNTS_TOKEN_SECONDARY", &token("b"))),
                |primary, secondary| Ok(InternalTokens::new(primary, secondary)),
            )
            .unwrap();
        let mut guard = InternalToken::accounts(Some(token("a"))).with_tokens(pair);
        let admitted =
            |guard: &mut InternalToken, letter: &str| guard.call(bearer(&token(letter))).is_ok();
        assert!(admitted(&mut guard, "a") && admitted(&mut guard, "b"));
        assert!(!admitted(&mut guard, "c"));
        // The standby becomes the primary and a new standby arrives.
        std::fs::write(&primary, token("b")).unwrap();
        std::fs::write(&secondary, token("c")).unwrap();
        reloader.poll();
        let results = ["a", "b", "c"].map(|letter| admitted(&mut guard, letter));
        std::fs::remove_dir_all(&directory).unwrap();
        assert_eq!(results, [false, true, true]);
        assert!(!format!("{guard:?}").contains(&token("b")));

        // An API without a token stays off whatever it is given.
        let mut off = InternalToken::accounts(None).with_tokens(ReloadableSecret::fixed(
            InternalTokens::new(&token("a"), None),
        ));
        assert!(off.call(bearer(&token("a"))).is_err());
    }
}
