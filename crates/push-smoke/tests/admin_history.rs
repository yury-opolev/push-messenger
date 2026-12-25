//! An admin reads another owner's agent through the real services, a disabled person is
//! cut off, and an admin deletes the agent of a disabled owner. Real auth-svc (with its
//! operator listener), worker, message-svc and gateway on PostgreSQL and Redis. No cloud or
//! mocks.

mod common;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use push_auth_core::entra::testing::{KEY_A, StubOpenId, TENANT, sign};
use push_proto::v1::frame::Body;
use push_proto::v1::{
    self, Capability, ContentType, FetchHistory, Identify, OpenDirect, Send, request, response,
};
use push_proto::{decode_frame, encode_frame, id_bytes};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use uuid::Uuid;

use common::{Containers, Stack};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A signed-in account: its user id and access token.
struct Account {
    user: Uuid,
    token: String,
}

/// What the chats leave behind, for the checks that follow.
struct Chats {
    direct: Uuid,
    group: Uuid,
    image_message: Uuid,
    image_attachment: Uuid,
}

async fn post(
    http: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let mut request = http.post(url).json(&body);
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

async fn post_ok(http: &reqwest::Client, url: &str, bearer: Option<&str>, body: Value) -> Value {
    let (status, answer) = post(http, url, bearer, body).await;
    assert!((200..300).contains(&status), "{url}: {status} {answer}");
    answer
}

async fn get(http: &reqwest::Client, url: &str, token: &str) -> (u16, Value) {
    let response = http.get(url).bearer_auth(token).send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

async fn get_ok(http: &reqwest::Client, url: &str, token: &str) -> Value {
    let (status, answer) = get(http, url, token).await;
    assert_eq!(status, 200, "{url}: {answer}");
    answer
}

async fn device(http: &reqwest::Client, base: &str, registration: &str, name: &str) -> Account {
    let device = post_ok(
        http,
        &format!("{base}/v1/devices"),
        Some(registration),
        json!({"registration_id": Uuid::now_v7(), "name": name, "platform": "other"}),
    )
    .await;
    Account {
        user: device["user_id"].as_str().unwrap().parse().unwrap(),
        token: device["access_token"].as_str().unwrap().to_owned(),
    }
}

async fn person(http: &reqwest::Client, base: &str, stub: &StubOpenId, handle: &str) -> Account {
    let signed_in = post_ok(
        http,
        &format!("{base}/v1/auth/entra"),
        None,
        json!({"token": stub.token(&Uuid::new_v4().to_string()), "handle": handle}),
    )
    .await;
    let registration = signed_in["registration_token"].as_str().unwrap();
    device(http, base, registration, handle).await
}

async fn agent(
    http: &reqwest::Client,
    base: &str,
    stub: &StubOpenId,
    owner: &Account,
    handle: &str,
) -> Account {
    let reservation = post_ok(
        http,
        &format!("{base}/v1/agents"),
        Some(&owner.token),
        json!({"handle": handle, "display_name": "Watched Agent"}),
    )
    .await;
    let mut claims = stub.user_claims(TENANT, &Uuid::new_v4().to_string());
    claims.as_object_mut().unwrap().remove("scp");
    claims["idtyp"] = json!("app");
    let registration = post_ok(
        http,
        &format!("{base}/v1/auth/entra-app"),
        None,
        json!({"token": sign(KEY_A, &claims), "enrollment_code": reservation["enrollment_code"]}),
    )
    .await;
    let registration = registration["registration_token"].as_str().unwrap();
    device(http, base, registration, "Agent").await
}

async fn send(socket: &mut Socket, body: Body) {
    socket
        .send(Message::Binary(encode_frame(body).into()))
        .await
        .unwrap();
}

async fn next(socket: &mut Socket) -> Body {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Binary(bytes) => return decode_frame(&bytes).unwrap(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected socket message {other:?}"),
            }
        }
    })
    .await
    .expect("socket frame within 15 seconds")
}

async fn ready(url: &str, token: &str) -> Socket {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (mut socket, _) = connect_async(url).await.unwrap();
            let capabilities = vec![Capability::Attachments.into()];
            let token = token.to_owned();
            send(
                &mut socket,
                Body::Identify(Identify {
                    token,
                    capabilities,
                    ..Identify::default()
                }),
            )
            .await;
            match socket.next().await.unwrap().unwrap() {
                Message::Binary(bytes)
                    if matches!(decode_frame(&bytes).unwrap(), Body::Ready(_)) =>
                {
                    return socket;
                }
                Message::Close(Some(frame)) if u16::from(frame.code) == 4006 => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                other => panic!("identify failed {other:?}"),
            }
        }
    })
    .await
    .expect("worker relayed device within 30 seconds")
}

async fn request(socket: &mut Socket, id: u64, body: request::Body) -> response::Body {
    let body = Some(body);
    let request_id = id;
    send(socket, Body::Request(v1::Request { request_id, body })).await;
    loop {
        match next(socket).await {
            Body::Response(answer) if answer.request_id == id => return answer.body.unwrap(),
            Body::Error(error) => panic!("request failed {error:?}"),
            _ => {}
        }
    }
}

/// Sends `text` with `attachments` and waits until `recipient` gets it; the message id.
async fn converse(
    sender: &mut Socket,
    recipient: &mut Socket,
    conversation: Uuid,
    text: &str,
    attachments: Vec<v1::AttachmentRef>,
) -> Uuid {
    let client_msg_id = id_bytes(Uuid::now_v7());
    send(
        sender,
        Body::Send(Send {
            client_msg_id: client_msg_id.clone(),
            conversation_id: id_bytes(conversation),
            content_type: ContentType::Text.into(),
            body: text.as_bytes().to_vec(),
            client_ts: None,
            attachments,
            ..Default::default()
        }),
    )
    .await;
    let message_id = loop {
        if let Body::SendAck(ack) = next(sender).await {
            assert_eq!(ack.client_msg_id, client_msg_id);
            break Uuid::from_slice(&ack.message_id).unwrap();
        }
    };
    loop {
        if let Body::Deliver(entry) = next(recipient).await
            && entry.client_msg_id == client_msg_id
        {
            return message_id;
        }
    }
}

/// The datastores of a stack with attachments and groups, and the stub issuer.
async fn datastores(stub: &StubOpenId) -> (common::Datastores, Containers) {
    let (mut datastores, containers) = common::attachments_datastores().await;
    datastores.auth.extend(stub.variables());
    datastores
        .auth
        .push(("PUSH_AUTH_PROVIDERS".into(), "entra,entra-app".into()));
    datastores.gateway.push(("PUSH_GROUPS".into(), "1".into()));
    datastores.worker.extend([
        ("PUSH_EMAIL_SENDER".into(), "none".into()),
        ("PUSH_DEV_MAILBOX".into(), "0".into()),
    ]);
    (datastores, containers)
}

/// The person asks the agent for contact, and the owner approves; the person and the
/// owner become contacts too, so the owner can make a group of them.
async fn connect(
    http: &reqwest::Client,
    stack: &Stack,
    people: [&Account; 2],
    agent: &Account,
    sockets: &mut [Socket; 2],
) {
    let [owner, friend] = people;
    let [owner_socket, friend_socket] = sockets;
    let asked = request(
        friend_socket,
        1,
        request::Body::ContactRequest(v1::ContactRequest {
            user_id: id_bytes(agent.user),
        }),
    )
    .await;
    assert!(matches!(asked, response::Body::Contact(_)), "{asked:?}");
    let approve = format!(
        "{}/v1/agents/{}/requests/{}/approve",
        stack.auth_url, agent.user, friend.user
    );
    let status = http
        .post(approve)
        .bearer_auth(&owner.token)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, 204);
    request(
        friend_socket,
        2,
        request::Body::ContactRequest(v1::ContactRequest {
            user_id: id_bytes(owner.user),
        }),
    )
    .await;
    request(
        owner_socket,
        3,
        request::Body::ContactAccept(v1::ContactAccept {
            user_id: id_bytes(friend.user),
        }),
    )
    .await;
}

/// The person uploads a generated PNG to the gateway; its attachment id.
async fn upload_image(http: &reqwest::Client, stack: &Stack, token: &str) -> Uuid {
    let image = image::RgbImage::from_fn(32, 32, |x, y| image::Rgb([x as u8, y as u8, 7]));
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let origin = stack
        .socket_url
        .replace("ws://", "http://")
        .replace("/v1/socket", "");
    let response = http
        .post(format!("{origin}/v1/attachments"))
        .bearer_auth(token)
        .body(png)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    let uploaded: Value = response.json().await.unwrap();
    uploaded["attachment_id"].as_str().unwrap().parse().unwrap()
}

/// The person chats with the agent and sends an image; the owner makes a group of the
/// agent and the person, in which the person writes too.
async fn chat(
    http: &reqwest::Client,
    stack: &Stack,
    accounts: [&Account; 3],
    sockets: &mut [Socket; 3],
) -> Chats {
    let [_, friend, agent] = accounts;
    let [owner_socket, friend_socket, agent_socket] = sockets;
    let response::Body::DirectOpened(opened) = request(
        friend_socket,
        10,
        request::Body::OpenDirect(OpenDirect {
            peer_user_id: id_bytes(agent.user),
        }),
    )
    .await
    else {
        panic!("a direct conversation");
    };
    let direct = Uuid::from_slice(&opened.conversation_id).unwrap();
    converse(
        friend_socket,
        agent_socket,
        direct,
        "hello agent",
        Vec::new(),
    )
    .await;
    let image_attachment = upload_image(http, stack, &friend.token).await;
    let reference = v1::AttachmentRef {
        attachment_id: id_bytes(image_attachment),
    };
    let image_message = converse(
        friend_socket,
        agent_socket,
        direct,
        "a picture",
        vec![reference],
    )
    .await;
    let response::Body::GroupCreated(created) = request(
        owner_socket,
        11,
        request::Body::CreateGroup(v1::CreateGroup {
            title: "Shared".to_owned(),
            member_ids: vec![id_bytes(agent.user), id_bytes(friend.user)],
        }),
    )
    .await
    else {
        panic!("a group");
    };
    let group = Uuid::from_slice(&created.conversation_id).unwrap();
    converse(
        friend_socket,
        owner_socket,
        group,
        "hello group",
        Vec::new(),
    )
    .await;
    Chats {
        direct,
        group,
        image_message,
        image_attachment,
    }
}

/// The operator makes `user` an admin through the operator listener.
async fn grant_admin(http: &reqwest::Client, stack: &Stack, user: Uuid) {
    let url = format!("{}/v1/admin/users/admin", stack.admin_url.as_ref().unwrap());
    let granted = post_ok(
        http,
        &url,
        Some(stack.admin_token),
        json!({"user_id": user, "is_admin": true}),
    )
    .await;
    assert_eq!(granted["is_admin"], true, "{granted}");
}

/// What `token` reads of the agent's history at `prefix` (`/v1/agents` for an owner,
/// `/v1/admin/agents` for an admin): the conversations, and the messages of each chat.
async fn read_history(
    http: &reqwest::Client,
    stack: &Stack,
    prefix: &str,
    (token, agent): (&str, Uuid),
    chats: &Chats,
) -> Vec<Value> {
    let base = format!("{}{prefix}/{agent}/conversations", stack.auth_url);
    let mut read = vec![get_ok(http, &base, token).await];
    for conversation in [chats.direct, chats.group] {
        let url = format!("{base}/{conversation}/messages");
        read.push(get_ok(http, &url, token).await);
    }
    read
}

/// The path of an attachment link, without its expiry and signature, and the bytes it
/// serves from the gateway.
async fn read_attachment(
    http: &reqwest::Client,
    stack: &Stack,
    prefix: &str,
    (token, agent): (&str, Uuid),
    chats: &Chats,
) -> (String, Vec<u8>) {
    let url = format!(
        "{}{prefix}/{agent}/conversations/{}/messages/{}/attachments/{}/link",
        stack.auth_url, chats.direct, chats.image_message, chats.image_attachment
    );
    let link = get_ok(http, &url, token).await;
    let relative = link["url"].as_str().unwrap();
    let origin = stack
        .socket_url
        .replace("ws://", "http://")
        .replace("/v1/socket", "");
    let response = http
        .get(format!("{origin}{relative}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{relative}");
    let path = relative.split('?').next().unwrap().to_owned();
    (path, response.bytes().await.unwrap().to_vec())
}

/// The admin lists the agent with its owner, and reads exactly what the owner reads.
async fn assert_admin_reads_what_the_owner_reads(
    http: &reqwest::Client,
    stack: &Stack,
    people: [&Account; 2],
    agent: &Account,
    chats: &Chats,
) {
    let [owner, admin] = people;
    let listed = get_ok(
        http,
        &format!("{}/v1/admin/agents", stack.auth_url),
        &admin.token,
    )
    .await;
    let found = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|listed| listed["user_id"] == agent.user.to_string())
        .expect("the agent is listed");
    assert_eq!(found["owner"]["user_id"], owner.user.to_string());
    let by_owner = read_history(http, stack, "/v1/agents", (&owner.token, agent.user), chats).await;
    let by_admin = read_history(
        http,
        stack,
        "/v1/admin/agents",
        (&admin.token, agent.user),
        chats,
    )
    .await;
    assert_eq!(by_admin, by_owner);
    assert_eq!(by_admin[0]["conversations"].as_array().unwrap().len(), 2);
    let admin_link = read_attachment(
        http,
        stack,
        "/v1/admin/agents",
        (&admin.token, agent.user),
        chats,
    )
    .await;
    let owner_link =
        read_attachment(http, stack, "/v1/agents", (&owner.token, agent.user), chats).await;
    assert_eq!(admin_link, owner_link);
    assert!(
        admin_link.1.starts_with(b"\x89PNG"),
        "the link serves the image"
    );
}

/// A person who is no admin gets 404 on the admin list; so does the admin's own owner
/// route for an agent the admin does not own.
async fn assert_non_admin_is_not_found(
    http: &reqwest::Client,
    stack: &Stack,
    friend: &Account,
    admin: &Account,
    agent: &Account,
) {
    let (status, _) = get(
        http,
        &format!("{}/v1/admin/agents", stack.auth_url),
        &friend.token,
    )
    .await;
    assert_eq!(status, 404);
    let owner_route = format!("{}/v1/agents/{}/conversations", stack.auth_url, agent.user);
    let (status, _) = get(http, &owner_route, &admin.token).await;
    assert_eq!(status, 404, "an admin who does not own the agent");
}

/// The close code of `socket`, which must close within 10 seconds.
async fn close_code(socket: &mut Socket) -> u16 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Message::Close(Some(frame)) = socket.next().await.unwrap().unwrap() {
                break u16::from(frame.code);
            }
        }
    })
    .await
    .expect("the socket closes within 10 seconds")
}

/// The operator disables `person`.
async fn disable_person(http: &reqwest::Client, stack: &Stack, person: &Account) {
    let url = format!(
        "{}/v1/admin/users/disable",
        stack.admin_url.as_ref().unwrap()
    );
    let disabled = post_ok(
        http,
        &url,
        Some(stack.admin_token),
        json!({"user_id": person.user}),
    )
    .await;
    assert!(disabled["disabled_at"].is_string(), "{disabled}");
}

/// The operator disables the person: the open socket closes with 4003 within 10 seconds.
async fn disable(http: &reqwest::Client, stack: &Stack, friend: &Account, socket: &mut Socket) {
    disable_person(http, stack, friend).await;
    assert_eq!(close_code(socket).await, 4003);
}

/// The owner is disabled, so only an admin can stop the agent: the admin deletes it and
/// its open socket closes with 4003. A second delete is 404.
async fn assert_admin_deletes_a_disabled_owners_agent(
    http: &reqwest::Client,
    stack: &Stack,
    people: [&Account; 2],
    agent: (&Account, &mut Socket),
) {
    let [owner, admin] = people;
    let (agent, socket) = agent;
    disable_person(http, stack, owner).await;
    // The agent keeps running: it answers, so the close below comes from the delete.
    let asked = request(
        socket,
        30,
        request::Body::ListConversations(v1::ListConversations::default()),
    )
    .await;
    assert!(
        matches!(asked, response::Body::Conversations(_)),
        "{asked:?}"
    );
    let url = format!("{}/v1/admin/agents/{}", stack.auth_url, agent.user);
    let deleted = http.delete(&url).bearer_auth(&admin.token).send().await;
    assert_eq!(deleted.unwrap().status(), 204);
    assert_eq!(close_code(socket).await, 4003);
    let again = http.delete(&url).bearer_auth(&admin.token).send().await;
    assert_eq!(again.unwrap().status(), 404);
}

/// Whether `entries` hold a message of `sender` with `text`.
fn holds(entries: &Value, sender: Uuid, text: &str) -> bool {
    entries["entries"].as_array().unwrap().iter().any(|entry| {
        entry["sender_id"] == sender.to_string() && entry["body"].as_str() == Some(text)
    })
}

/// The owner still reads the disabled person's old messages: in the agent's history, and
/// in the group they share, through the owner's own socket.
async fn assert_old_messages_remain(
    http: &reqwest::Client,
    stack: &Stack,
    accounts: [&Account; 3],
    chats: &Chats,
) {
    let [owner, friend, agent] = accounts;
    let history = read_history(http, stack, "/v1/agents", (&owner.token, agent.user), chats).await;
    assert!(holds(&history[1], friend.user, "hello agent"));
    assert!(holds(&history[2], friend.user, "hello group"));
    let mut socket = ready(&stack.socket_url, &owner.token).await;
    let response::Body::History(page) = request(
        &mut socket,
        20,
        request::Body::FetchHistory(FetchHistory {
            conversation_id: id_bytes(chats.group),
            before_seq: None,
            limit: 0,
        }),
    )
    .await
    else {
        panic!("a history page");
    };
    assert!(page.entries.iter().any(|entry| {
        entry.sender_id == id_bytes(friend.user) && entry.body.as_deref() == Some(b"hello group")
    }));
}

#[tokio::test]
async fn an_admin_reads_another_owners_agent_and_a_disabled_person_is_cut_off() {
    let stub = StubOpenId::start().await;
    let (datastores, _containers) = datastores(&stub).await;
    let stack = Stack::start_with_admin(datastores).await;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let base = &stack.auth_url;
    let owner = person(&http, base, &stub, "history_owner").await;
    let friend = person(&http, base, &stub, "history_friend").await;
    let admin = person(&http, base, &stub, "history_admin").await;
    let agent = agent(&http, base, &stub, &owner, "history_agent").await;
    let url = &stack.socket_url;
    let owner_socket = ready(url, &owner.token).await;
    let friend_socket = ready(url, &friend.token).await;
    let agent_socket = ready(url, &agent.token).await;
    let mut sockets = [owner_socket, friend_socket];
    connect(&http, &stack, [&owner, &friend], &agent, &mut sockets).await;
    let [owner_socket, friend_socket] = sockets;
    let mut sockets = [owner_socket, friend_socket, agent_socket];
    let chats = chat(&http, &stack, [&owner, &friend, &agent], &mut sockets).await;
    let [_, mut friend_socket, mut agent_socket] = sockets;

    grant_admin(&http, &stack, admin.user).await;
    assert_admin_reads_what_the_owner_reads(&http, &stack, [&owner, &admin], &agent, &chats).await;
    assert_non_admin_is_not_found(&http, &stack, &friend, &admin, &agent).await;
    disable(&http, &stack, &friend, &mut friend_socket).await;
    assert_old_messages_remain(&http, &stack, [&owner, &friend, &agent], &chats).await;
    let agent_side = (&agent, &mut agent_socket);
    assert_admin_deletes_a_disabled_owners_agent(&http, &stack, [&owner, &admin], agent_side).await;
    stack.stop().await;
}
