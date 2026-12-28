//! The three forms of a download (a token, a link with its signature in a header, a link with
//! its signature in the URL), each switched on and off, for a member and for the owner of an
//! agent.

use push_proto::SIGNATURE_HEADER;
use push_proto::v1::AttachmentLinkReply;

use super::downloads::acked;
use super::token_downloads::{BOTH, log, refused};
use super::*;

const ALL: DownloadMethods = DownloadMethods {
    token: true,
    header: true,
    query: true,
};

/// An image that `sender` sent to the agent of `owner`, with every form of its links.
struct Shared {
    stack: Stack,
    image: Uuid,
    message: Vec<u8>,
    chat: Uuid,
    sender: (Uuid, Uuid),
    owner: (Uuid, Uuid),
    agent: UserId,
    socket: Socket,
}

impl Shared {
    async fn new(methods: DownloadMethods) -> Self {
        Self::between(methods, methods).await
    }

    /// Behind a gateway that takes `gateway`, a message-svc that takes `methods`.
    async fn between(gateway: DownloadMethods, methods: DownloadMethods) -> Self {
        let tweak = |settings: &mut AttachmentSettings| settings.download_methods = methods;
        let stack = stack_between(true, 60, Some(gateway), tweak).await;
        let (owner, sender) = (person(&stack).await, person(&stack).await);
        let agent = UserId::new();
        let svc = &stack.messaging;
        svc.enroll_agent(UserId(owner.0), agent).await.unwrap();
        let any = push_domain::AgentPolicy::AutoAny;
        let policy = svc.set_agent_policy(UserId(owner.0), agent, any);
        policy.await.unwrap();
        svc.contact_request(UserId(sender.0), agent).await.unwrap();
        let chat = svc.open_direct(UserId(sender.0), agent).await.unwrap().0;
        let image = uploaded(&stack, sender.0, sender.1, png(16)).await;
        let mut socket = ready(&stack, sender.0, sender.1, &BOTH).await;
        send(&mut socket, message(&id_bytes(chat), "for it", &[image])).await;
        let message = acked(&mut socket).await;
        Self {
            stack,
            image,
            message,
            chat,
            sender,
            owner,
            agent,
            socket,
        }
    }

    /// What `AttachmentLink` answers the sender.
    async fn member_link(&mut self) -> AttachmentLinkReply {
        let link = request::Body::AttachmentLink(v1::AttachmentLink {
            message_id: self.message.clone(),
            attachment_id: id_bytes(self.image),
        });
        let Body::Response(v1::Response {
            body: Some(response::Body::AttachmentLink(link)),
            ..
        }) = request(&mut self.socket, 7, link).await
        else {
            panic!("no link");
        };
        link
    }

    /// What the owner view answers while `methods` are on.
    async fn owner_link(&self, methods: DownloadMethods) -> AttachmentLinkReply {
        let mut settings = AttachmentSettings::new(ReloadableSecret::fixed(
            LinkKeys::build(LINK_KEY, None).unwrap(),
        ));
        settings.download_methods = methods;
        let owners =
            AgentOwnersApi::new(Arc::clone(&self.stack.messaging)).with_attachments(settings);
        let request = AgentAttachmentLinkRequest {
            agent: Some(AgentRef {
                owner_user_id: id_bytes(self.owner.0),
                agent_user_id: id_bytes(self.agent.0),
            }),
            conversation_id: id_bytes(self.chat),
            message_id: self.message.clone(),
            attachment_id: id_bytes(self.image),
        };
        let link = owners.attachment_link(tonic::Request::new(request)).await;
        link.unwrap().into_inner()
    }

    /// A whole link of the sender's, as a server with every form on signs it.
    fn whole_member_link(&self) -> AttachmentLinkReply {
        let expires_at = (now() + 60) * 1_000_000;
        let keys = LinkKeys::build(LINK_KEY, None).unwrap();
        let signature = keys.sign(self.image, expires_at, self.sender.0);
        let user = self.sender.0;
        let unsigned = format!("/v1/attachments/{}?exp={expires_at}&u={user}", self.image);
        AttachmentLinkReply {
            url: format!("{unsigned}&sig={signature}"),
            expires_at,
            url_without_signature: unsigned,
            signature,
        }
    }

    async fn by_token(&self, (user, device): (Uuid, Uuid)) -> reqwest::Response {
        let url = format!("/v1/attachments/{}", self.image);
        let request = reqwest::Client::new().get(self.stack.url(&url));
        let request = request.bearer_auth(self.stack.token(user, device));
        request.send().await.unwrap()
    }

    async fn by_header(&self, link: &AttachmentLinkReply) -> reqwest::Response {
        let url = self.stack.url(&link.url_without_signature);
        let request = reqwest::Client::new().get(url);
        let request = request.header(SIGNATURE_HEADER, &link.signature);
        request.send().await.unwrap()
    }

    async fn by_query(&self, link: &AttachmentLinkReply) -> reqwest::Response {
        reqwest::get(self.stack.url(&link.url)).await.unwrap()
    }
}

/// `answer` is the image when its form is on, else the refusal of a form that is off.
async fn assert_taken(answer: reqwest::Response, is_on: bool, case: &str) {
    if is_on {
        assert_eq!(answer.status(), 200, "{case}");
        assert_eq!(answer.headers()["content-type"], "image/png", "{case}");
    } else {
        let off = (403, "download_method_off".to_owned());
        assert_eq!(refused(answer).await, off, "{case}");
    }
}

/// `link` has the parts of the forms that are on, and nothing of the others.
fn assert_parts(link: &AttachmentLinkReply, methods: DownloadMethods, case: &str) {
    assert_eq!(link.url.contains("&sig="), methods.query, "{case}");
    assert_eq!(link.url.is_empty(), !methods.query, "{case}");
    assert_eq!(!link.signature.is_empty(), methods.header, "{case}");
    let unsigned = &link.url_without_signature;
    assert_eq!(!unsigned.is_empty(), methods.header, "{case}");
    assert!(!unsigned.contains("sig"), "{case}");
}

async fn check_forms(methods: DownloadMethods) {
    let mut shared = Shared::new(methods).await;
    let member = (
        shared.sender,
        shared.member_link().await,
        shared.whole_member_link(),
    );
    let owner = (
        shared.owner,
        shared.owner_link(methods).await,
        shared.owner_link(ALL).await,
    );
    for (reader, given, whole) in [member, owner] {
        let who = if reader == shared.owner {
            "owner"
        } else {
            "member"
        };
        let case = format!("{who} {methods:?}");
        assert_parts(&given, methods, &case);
        assert_taken(shared.by_token(reader).await, methods.token, &case).await;
        assert_taken(shared.by_header(&whole).await, methods.header, &case).await;
        assert_taken(shared.by_query(&whole).await, methods.query, &case).await;
        if methods.header {
            assert_taken(shared.by_header(&given).await, true, &case).await;
        }
        if methods.query {
            assert_taken(shared.by_query(&given).await, true, &case).await;
        }
    }
    shared.stack.stop().await;
}

#[tokio::test]
async fn each_combination_of_forms_takes_what_is_on_and_refuses_the_rest() {
    for bits in 1..8_u8 {
        check_forms(DownloadMethods {
            token: bits & 1 != 0,
            header: bits & 2 != 0,
            query: bits & 4 != 0,
        })
        .await;
    }
}

/// The gateway still has every form on, as with a setting of its own or during an upgrade.
#[tokio::test]
async fn message_svc_refuses_a_form_that_only_the_gateway_takes() {
    for bits in 1..8_u8 {
        let methods = DownloadMethods {
            token: bits & 1 != 0,
            header: bits & 2 != 0,
            query: bits & 4 != 0,
        };
        let shared = Shared::between(ALL, methods).await;
        let member = (shared.sender, shared.whole_member_link());
        let owner = (shared.owner, shared.owner_link(ALL).await);
        for (reader, link) in [member, owner] {
            let case = format!("{} {methods:?}", reader == shared.owner);
            assert_taken(shared.by_token(reader).await, methods.token, &case).await;
            assert_taken(shared.by_header(&link).await, methods.header, &case).await;
            assert_taken(shared.by_query(&link).await, methods.query, &case).await;
            let url = shared.stack.url(&link.url);
            let head = reqwest::Client::new().head(&url).send().await.unwrap();
            assert_eq!(head.status() == 200, methods.query, "{case}");
            assert_eq!(head.status() == 403, !methods.query, "{case}");
            let part = reqwest::Client::new()
                .get(&url)
                .header("range", "bytes=0-3");
            assert_taken(part.send().await.unwrap(), methods.query, &case).await;
        }
        shared.stack.stop().await;
    }
}

#[tokio::test]
async fn the_gateway_refuses_a_form_that_only_message_svc_takes() {
    let only_token = DownloadMethods {
        token: true,
        header: false,
        query: false,
    };
    let shared = Shared::between(only_token, ALL).await;
    let link = shared.whole_member_link();
    let case = "the gateway takes only the token";
    assert_taken(shared.by_token(shared.sender).await, true, case).await;
    assert_taken(shared.by_header(&link).await, false, case).await;
    assert_taken(shared.by_query(&link).await, false, case).await;
    shared.stack.stop().await;
}

#[tokio::test]
async fn a_signature_in_the_header_gets_the_same_as_in_the_url() {
    let mut shared = Shared::new(ALL).await;
    for link in [shared.member_link().await, shared.owner_link(ALL).await] {
        let (by_header, by_query) = (shared.by_header(&link).await, shared.by_query(&link).await);
        assert_eq!(by_header.status(), 200);
        let mut headers = by_header.headers().clone();
        assert_eq!(headers.remove("vary").unwrap(), SIGNATURE_HEADER);
        let cache = headers["cache-control"].to_str().unwrap().to_owned();
        assert!(cache.starts_with("private, max-age="), "{cache}");
        let mut expected = by_query.headers().clone();
        for name in ["date", "cache-control"] {
            headers.remove(name);
            expected.remove(name);
        }
        assert_eq!(headers, expected);
        assert_eq!(
            by_header.bytes().await.unwrap(),
            by_query.bytes().await.unwrap()
        );

        let forged = AttachmentLinkReply {
            signature: "AAAA".to_owned(),
            ..link.clone()
        };
        let forged = shared.by_header(&forged).await;
        assert_eq!(refused(forged).await, (403, "forbidden".to_owned()));
        let empty = AttachmentLinkReply {
            signature: String::new(),
            ..link
        };
        let empty = shared.by_header(&empty).await;
        assert_eq!(refused(empty).await, (403, "forbidden".to_owned()));
    }
    shared.stack.stop().await;
}

#[tokio::test]
async fn a_signature_in_the_header_beside_another_form_is_ambiguous_and_never_logged() {
    let log = log();
    let mut shared = Shared::new(ALL).await;
    let link = shared.member_link().await;
    let twice = AttachmentLinkReply {
        url_without_signature: link.url.clone(),
        ..link.clone()
    };
    let twice = shared.by_header(&twice).await;
    assert_eq!(refused(twice).await, (400, "bad_request".to_owned()));
    let bare = shared
        .stack
        .url(&format!("/v1/attachments/{}", shared.image));
    let token = shared.stack.token(shared.sender.0, shared.sender.1);
    let both = reqwest::Client::new()
        .get(bare)
        .bearer_auth(token)
        .header(SIGNATURE_HEADER, &link.signature);
    let both = both.send().await.unwrap();
    assert_eq!(refused(both).await, (400, "bad_request".to_owned()));
    assert_eq!(shared.by_header(&link).await.status(), 200);
    shared.stack.stop().await;

    let log = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(log.contains("gateway"), "the log is captured");
    assert!(!log.contains(&link.signature));
}
