//! [`AgentServer`], a gateway for an agent's own tests: it tells the agent about accepted
//! contacts, brings it their texts, and answers its listings as late as a test asks for.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use push_domain::{ConversationId, DeviceId, UserId};
use push_proto::v1::frame::Body;
use push_proto::v1::{self, request, response};
use push_proto::{decode_frame, encode_frame};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use super::{Server, id_bytes, now_us};

type Identity = Arc<Mutex<(UserId, DeviceId)>>;

/// A gateway that serves one agent. Every contact is accepted, the owner's inbound policy
/// is `contacts`, and what the agent sends is kept.
pub struct AgentServer {
    pub url: String,
    world: Arc<Mutex<World>>,
}

/// A chat the agent is a member of.
struct Chat {
    id: ConversationId,
    group: bool,
    peer: UserId,
}

#[derive(Default)]
struct World {
    contacts: Vec<UserId>,
    chats: Vec<Chat>,
    last_seq: i64,
    /// What others wrote, oldest first.
    history: Vec<v1::Deliver>,
    /// The bodies the agent sent, with their chats.
    sent: Vec<(ConversationId, String)>,
    /// What the agent said about its approvals with each of them.
    stated: Vec<(ConversationId, Option<bool>)>,
    /// The bodies the agent edited its messages to, with their chats.
    edits: Vec<(ConversationId, String)>,
    /// The listings of conversations asked for.
    listings: usize,
    /// How long a listing of conversations takes.
    listing_delay: Duration,
    /// Where frames for the live connection go.
    live: Option<mpsc::UnboundedSender<Body>>,
    /// Closes the live connection with a code.
    kick: Option<mpsc::UnboundedSender<u16>>,
    /// `Identify` is answered by closing with this code.
    refusal: Option<u16>,
    /// New connections are dropped at once.
    away: bool,
}

impl AgentServer {
    pub async fn start(identity: Identity) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/socket", listener.local_addr().unwrap());
        let world = Arc::new(Mutex::new(World::default()));
        let served = world.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if lock(&served).away {
                    continue;
                }
                if let Ok(socket) = accept_async(stream).await {
                    let refusal = lock(&served).refusal;
                    tokio::spawn(match refusal {
                        Some(code) => futures_util::future::Either::Left(refuse(socket, code)),
                        None => {
                            let served = serve(socket, identity.clone(), served.clone());
                            futures_util::future::Either::Right(served)
                        }
                    });
                }
            }
        });
        Self { url, world }
    }

    /// From now on a listing of conversations is answered after `delay`.
    pub fn delay_listings(&self, delay: Duration) {
        lock(&self.world).listing_delay = delay;
    }

    /// `user` becomes the agent's accepted contact, and the agent is told.
    pub fn accept_contact(&self, user: UserId) {
        let mut world = lock(&self.world);
        world.contacts.push(user);
        world.push(Body::ContactEvent(v1::ContactEvent {
            user_id: id_bytes(user.0),
            state: v1::ContactState::Accepted.into(),
        }));
    }

    /// `sender` opens a direct chat with the agent; nobody tells the agent.
    pub fn new_direct(&self, sender: UserId) -> ConversationId {
        self.new_chat(sender, false)
    }

    /// `sender` and the agent are in a new group; nobody tells the agent.
    pub fn new_group(&self, sender: UserId) -> ConversationId {
        self.new_chat(sender, true)
    }

    fn new_chat(&self, peer: UserId, group: bool) -> ConversationId {
        let id = ConversationId::new();
        lock(&self.world).chats.push(Chat { id, group, peer });
        id
    }

    /// `sender` writes `text` in `conversation`, and the agent gets it.
    pub fn write(&self, conversation: ConversationId, sender: UserId, text: &str) {
        self.write_dated(conversation, sender, text, Duration::ZERO);
    }

    /// Another session of the owner, `sender`, writes `text` and says whether its approvals are
    /// off.
    pub fn write_stated(
        &self,
        conversation: ConversationId,
        (sender, approvals_off): (UserId, bool),
        text: &str,
    ) {
        let entry = v1::Deliver {
            approvals_off: Some(approvals_off),
            ..text_entry(conversation, sender, text)
        };
        lock(&self.world).delivered(entry);
    }

    /// `sender` sends the card `body`, and the agent gets it.
    pub fn write_card(&self, conversation: ConversationId, sender: UserId, body: &str) {
        let entry = v1::Deliver {
            content_type: v1::ContentType::Rich.into(),
            ..text_entry(conversation, sender, body)
        };
        lock(&self.world).delivered(entry);
    }

    /// Like [`AgentServer::write`], with a text stored `age` ago.
    pub fn write_dated(
        &self,
        conversation: ConversationId,
        sender: UserId,
        text: &str,
        age: Duration,
    ) {
        let entry = v1::Deliver {
            server_ts: now_us() - i64::try_from(age.as_micros()).unwrap(),
            ..text_entry(conversation, sender, text)
        };
        lock(&self.world).delivered(entry);
    }

    /// The connection drops, and no new one comes up before [`AgentServer::come_back`].
    pub fn go_away(&self) {
        let mut world = lock(&self.world);
        world.away = true;
        world.live = None;
    }

    /// From now on each connection is refused with `code`, such as 4008.
    pub fn refuse_connections(&self, code: u16) {
        lock(&self.world).refusal = Some(code);
    }

    /// The server closes the connection with `code`, such as 4001 when the sign-in ended.
    pub fn kick(&self, code: u16) {
        if let Some(kick) = &lock(&self.world).kick {
            let _ = kick.send(code);
        }
    }

    pub fn come_back(&self) {
        lock(&self.world).away = false;
    }

    /// How often the agent asked for its conversations so far.
    pub fn listings(&self) -> usize {
        lock(&self.world).listings
    }

    /// The bodies the agent sent in `conversation`, in order.
    pub fn sent_in(&self, conversation: ConversationId) -> Vec<String> {
        bodies_in(&lock(&self.world).sent, conversation)
    }

    /// What the agent said about its approvals with each message in `conversation`, in order.
    pub fn stated_in(&self, conversation: ConversationId) -> Vec<Option<bool>> {
        let stated = &lock(&self.world).stated;
        let there = stated.iter().filter(|(to, _)| *to == conversation);
        there.map(|(_, stated)| *stated).collect()
    }

    /// The bodies the agent edited its messages in `conversation` to, in order.
    pub fn edits_in(&self, conversation: ConversationId) -> Vec<String> {
        bodies_in(&lock(&self.world).edits, conversation)
    }
}

fn lock(world: &Mutex<World>) -> MutexGuard<'_, World> {
    world.lock().unwrap()
}

fn bodies_in(bodies: &[(ConversationId, String)], conversation: ConversationId) -> Vec<String> {
    let there = bodies.iter().filter(|(to, _)| *to == conversation);
    there.map(|(_, body)| body.clone()).collect()
}

fn conversation_of(id: &[u8]) -> ConversationId {
    ConversationId(Uuid::from_slice(id).unwrap_or_default())
}

fn text_entry(conversation: ConversationId, sender: UserId, text: &str) -> v1::Deliver {
    v1::Deliver {
        conversation_id: id_bytes(conversation.0),
        message_id: id_bytes(Uuid::now_v7()),
        client_msg_id: id_bytes(Uuid::now_v7()),
        kind: v1::EntryKind::Message.into(),
        sender_id: id_bytes(sender.0),
        content_type: v1::ContentType::Text.into(),
        body: Some(text.into()),
        server_ts: now_us(),
        ..Default::default()
    }
}

impl World {
    /// The agent gets `entry` as the newest one.
    fn delivered(&mut self, mut entry: v1::Deliver) {
        self.last_seq += 1;
        entry.seq = self.last_seq;
        self.history.push(entry.clone());
        self.push(Body::Deliver(entry));
    }

    fn push(&self, body: Body) {
        if let Some(live) = &self.live {
            let _ = live.send(body);
        }
    }

    fn listing(&self, me: UserId) -> response::Body {
        let summary = |chat: &Chat| v1::ConversationSummary {
            conversation_id: id_bytes(chat.id.0),
            kind: if chat.group {
                v1::ConversationKind::Group.into()
            } else {
                v1::ConversationKind::Direct.into()
            },
            members: vec![id_bytes(me.0), id_bytes(chat.peer.0)],
            last_seq: self.last_seq,
            ..Default::default()
        };
        response::Body::Conversations(v1::ConversationList {
            conversations: self.chats.iter().map(summary).collect(),
        })
    }

    fn open_direct(&mut self, peer: UserId) -> response::Body {
        let known = self
            .chats
            .iter()
            .find(|chat| !chat.group && chat.peer == peer);
        let id = known.map_or_else(ConversationId::new, |chat| chat.id);
        if known.is_none() {
            self.chats.push(Chat {
                id,
                group: false,
                peer,
            });
        }
        response::Body::DirectOpened(v1::DirectOpened {
            conversation_id: id_bytes(id.0),
            audit: None,
        })
    }

    /// The newest entries of a chat before a `seq`, as many as asked for.
    fn page(&self, fetch: &v1::FetchHistory) -> response::Body {
        let mut entries = self.history.clone();
        entries.retain(|entry| {
            entry.conversation_id == fetch.conversation_id
                && fetch.before_seq.is_none_or(|before| entry.seq < before)
        });
        let limit = usize::try_from(fetch.limit).unwrap_or(usize::MAX);
        let entries = entries.split_off(entries.len().saturating_sub(limit));
        response::Body::History(v1::HistoryPage {
            entries,
            has_more: false,
            reaction_rev: None,
        })
    }

    fn contact_list(&self) -> response::Body {
        let contact = |user: &UserId| v1::Contact {
            user_id: id_bytes(user.0),
            state: v1::ContactState::Accepted.into(),
            audit: None,
        };
        response::Body::Contacts(v1::ContactList {
            contacts: self.contacts.iter().map(contact).collect(),
        })
    }

    fn answer(&mut self, me: UserId, body: Option<request::Body>) -> response::Body {
        match body {
            Some(request::Body::ListConversations(_)) => self.listing(me),
            Some(request::Body::ListContacts(_)) => self.contact_list(),
            Some(request::Body::OpenDirect(open)) => self.open_direct(UserId(
                Uuid::from_slice(&open.peer_user_id).unwrap_or_default(),
            )),
            Some(request::Body::FetchHistory(fetch)) => self.page(&fetch),
            Some(request::Body::GetAgentSettings(_)) => {
                response::Body::AgentSettings(v1::AgentSettings {
                    inbound: v1::InboundPolicy::Contacts.into(),
                    requests: v1::OutgoingPolicy::Ask.into(),
                    chats: v1::OutgoingPolicy::Ask.into(),
                    groups: v1::OutgoingPolicy::Off.into(),
                    calls: v1::OutgoingPolicy::Off.into(),
                    ..Default::default()
                })
            }
            Some(request::Body::ListOutgoingActions(_)) => {
                response::Body::OutgoingActions(v1::OutgoingActionList::default())
            }
            _ => response::Body::Done(v1::Done {}),
        }
    }

    /// Keeps what the agent sent and acknowledges it.
    fn stored(&mut self, send: v1::Send) -> Body {
        let conversation = conversation_of(&send.conversation_id);
        let body = String::from_utf8(send.body).unwrap();
        self.sent.push((conversation, body));
        self.stated.push((conversation, send.approvals_off));
        self.acked(send.client_msg_id)
    }

    fn edited(&mut self, edit: v1::Edit) -> Body {
        let conversation = conversation_of(&edit.conversation_id);
        let body = String::from_utf8(edit.body).unwrap();
        self.edits.push((conversation, body));
        self.acked(edit.client_msg_id)
    }

    fn acked(&mut self, client_msg_id: Vec<u8>) -> Body {
        self.last_seq += 1;
        Body::SendAck(v1::SendAck {
            client_msg_id,
            message_id: id_bytes(Uuid::now_v7()),
            seq: self.last_seq,
            server_ts: now_us(),
        })
    }
}

/// Answers `frame` through `out`, a listing of conversations after its delay.
fn on_frame(
    frame: Body,
    identity: &Identity,
    world: &Arc<Mutex<World>>,
    out: &mpsc::UnboundedSender<Body>,
) {
    let (me, device) = *identity.lock().unwrap();
    let answer = match frame {
        Body::Identify(_) => Body::Ready(v1::Ready {
            user_id: id_bytes(me.0),
            device_id: id_bytes(device.0),
            heartbeat_ms: 30_000,
            ..Default::default()
        }),
        Body::Ping(_) => Body::Pong(v1::Pong {}),
        Body::Send(send) => lock(world).stored(send),
        Body::Edit(edit) => lock(world).edited(edit),
        Body::Request(request) => {
            let listing = matches!(request.body, Some(request::Body::ListConversations(_)));
            lock(world).listings += usize::from(listing);
            let delay = lock(world).listing_delay;
            let (world, out) = (world.clone(), out.clone());
            tokio::spawn(async move {
                if listing {
                    tokio::time::sleep(delay).await;
                }
                let body = Some(lock(&world).answer(me, request.body));
                let request_id = request.request_id;
                let _ = out.send(Body::Response(v1::Response { request_id, body }));
            });
            return;
        }
        _ => return,
    };
    let _ = out.send(answer);
}

/// Answers `Identify` by closing with `code`.
async fn refuse(mut socket: Server, code: u16) {
    let _ = socket.next().await;
    end(socket, code).await;
}

/// Closes with `code`, and reads on until the agent is gone: data that nobody read would reset
/// the connection, and the agent would never see the code.
async fn end(mut socket: Server, code: u16) {
    super::close(&mut socket, code).await;
    while let Some(Ok(_)) = socket.next().await {}
}

/// Serves one connection until the agent or [`AgentServer::go_away`] ends it.
async fn serve(mut socket: Server, identity: Identity, world: Arc<Mutex<World>>) {
    let (live, mut pushed) = mpsc::unbounded_channel();
    lock(&world).live = Some(live);
    let (kick, mut kicks) = mpsc::unbounded_channel();
    lock(&world).kick = Some(kick);
    let (out, mut answers) = mpsc::unbounded_channel();
    loop {
        let body = tokio::select! {
            message = socket.next() => {
                let Some(Ok(message)) = message else { return };
                if let Message::Binary(bytes) = message {
                    on_frame(decode_frame(&bytes).unwrap(), &identity, &world, &out);
                }
                continue;
            }
            Some(code) = kicks.recv() => return end(socket, code).await,
            body = pushed.recv() => body,
            body = answers.recv() => body,
        };
        let Some(body) = body else { return };
        let message = Message::Binary(encode_frame(body).into());
        if socket.send(message).await.is_err() {
            return;
        }
    }
}
