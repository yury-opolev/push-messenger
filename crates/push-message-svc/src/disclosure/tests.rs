//! Audit disclosure over the gRPC API, on the in-memory store.

use std::sync::Arc;

use chrono::{TimeZone, Utc};
use prost::Message;
use push_audit::{AuditConfig, OptOutRule};
use push_domain::audit::{AuditDisclosure, AuditReason, AuditSettings};
use push_domain::{
    ConversationId, DeviceId, Event, InMemoryStore, ManualClock, Messaging, RecordingNotifier,
    UserId,
};
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::internal::v1::notification::Kind;
use push_proto::internal::v1::{IdentifyRequest, IdentifyResponse, Notification};
use push_proto::v1::{
    self, ContactRequest, ContactState, CreateInvite, ErrorCode, ListContacts, ListConversations,
    OpenDirect, PreviewInvite, RedeemInvite, SetAuditOptOut, request, response,
};
use push_proto::{error_from_status, id_bytes};
use tonic::{Request, Status};

use crate::grpc::MessagingApi;
use crate::notify::notifications;
use crate::requests::test_calls::request_call;

type Svc = Messaging<InMemoryStore, Arc<ManualClock>, Arc<RecordingNotifier>>;

struct World {
    api: MessagingApi<InMemoryStore, Arc<ManualClock>, Arc<RecordingNotifier>>,
    svc: Arc<Svc>,
}

/// A world whose audit settings are `config`; `None` leaves audit off.
fn world(config: Option<AuditConfig>) -> World {
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap(),
    ));
    let notifier = Arc::new(RecordingNotifier::default());
    let mut svc = Messaging::new(InMemoryStore::default(), clock, notifier);
    if let Some(config) = config {
        svc = svc.with_audit(AuditSettings::new(config));
    }
    let svc = Arc::new(svc);
    World {
        api: MessagingApi::new(Arc::clone(&svc)),
        svc,
    }
}

/// Audit on, people allowed to opt out, records kept 90 days.
fn audit_on() -> AuditConfig {
    let mut config = AuditConfig {
        enabled: true,
        ..AuditConfig::default()
    };
    config.opt_out.people = OptOutRule::Allowed;
    config.retention.days = Some(90);
    config
}

fn recorded() -> v1::AuditDisclosure {
    v1::AuditDisclosure {
        recorded: true,
        retention_days: 90,
        reason: v1::AuditReason::MemberAudited.into(),
        self_opted_out: false,
    }
}

#[derive(Clone, Copy)]
struct Person {
    user: UserId,
    device: DeviceId,
}

impl World {
    async fn person(&self) -> Person {
        let person = Person {
            user: UserId::new(),
            device: DeviceId::new(),
        };
        let registered = self.svc.device_registered(person.device, person.user);
        registered.await.unwrap();
        person
    }

    async fn identify(&self, person: &Person) -> IdentifyResponse {
        let request = IdentifyRequest {
            user_id: id_bytes(person.user.0),
            device_id: id_bytes(person.device.0),
            issued_at: Utc::now().timestamp(),
        };
        let response = self.api.identify(Request::new(request)).await;
        response.unwrap().into_inner()
    }

    async fn request(&self, from: &Person, body: request::Body) -> Result<response::Body, Status> {
        let call = request_call(from.user, 7, Some(body));
        let response = self.api.request(Request::new(call)).await?.into_inner();
        Ok(response.body.unwrap())
    }

    async fn ask(&self, from: &Person, body: request::Body) -> response::Body {
        self.request(from, body).await.unwrap()
    }

    /// `from` asks `to` to be a contact; the answer.
    async fn contact_request(&self, from: &Person, to: &Person) -> response::Body {
        let ask = request::Body::ContactRequest(ContactRequest {
            user_id: id_bytes(to.user.0),
        });
        self.ask(from, ask).await
    }
}

fn open(peer: &Person) -> request::Body {
    request::Body::OpenDirect(OpenDirect {
        peer_user_id: id_bytes(peer.user.0),
    })
}

fn list() -> request::Body {
    request::Body::ListConversations(ListConversations::default())
}

fn contacts() -> request::Body {
    request::Body::ListContacts(ListContacts {})
}

fn opt_out(opted_out: Option<bool>) -> request::Body {
    request::Body::SetAuditOptOut(SetAuditOptOut { opted_out })
}

/// The answer with every audit field cleared: what a server without audit sends.
fn without_audit(mut body: response::Body) -> response::Body {
    match &mut body {
        response::Body::Contact(contact) => contact.audit = None,
        response::Body::Contacts(list) => list.contacts.iter_mut().for_each(|one| one.audit = None),
        response::Body::DirectOpened(opened) => opened.audit = None,
        response::Body::Conversations(list) => {
            list.conversations
                .iter_mut()
                .for_each(|one| one.audit = None);
        }
        _ => {}
    }
    body
}

fn encoded(body: &response::Body) -> Vec<u8> {
    let response = v1::Response {
        request_id: 7,
        body: Some(body.clone()),
    };
    response.encode_to_vec()
}

#[tokio::test]
async fn audit_off_answers_are_the_bytes_of_a_server_without_audit() {
    let off = world(None);
    let (alice, bob) = (off.person().await, off.person().await);
    let identified = off.identify(&alice).await;
    // The gateway passes reactions on only to a client that lists them.
    let reactions_only = push_proto::internal::v1::IdentifyResponse {
        capabilities: vec![
            v1::Capability::Reactions.into(),
            v1::Capability::ReactionsSeen.into(),
            v1::Capability::ContactRefusals.into(),
            v1::Capability::Computers.into(),
        ],
        ..Default::default()
    };
    assert_eq!(identified, reactions_only, "no audit and no status");
    let answers = [
        off.contact_request(&alice, &bob).await,
        off.ask(&bob, contacts()).await,
        off.contact_request(&bob, &alice).await,
        off.ask(&alice, open(&bob)).await,
        off.ask(&alice, list()).await,
    ];
    for answer in &answers {
        assert_eq!(encoded(answer), encoded(&without_audit(answer.clone())));
    }
    let response::Body::DirectOpened(opened) = &answers[3] else {
        panic!("not opened");
    };
    let mut pinned = vec![0x0a, 0x10];
    pinned.extend(&opened.conversation_id);
    assert_eq!(
        opened.encode_to_vec(),
        pinned,
        "the bytes of DirectOpened before audit"
    );
    let refused = off.request(&alice, opt_out(Some(true))).await.unwrap_err();
    assert_eq!(error_from_status(&refused).code(), ErrorCode::NotAvailable);
}

#[test]
fn a_flags_notification_without_audit_keeps_its_bytes() {
    let event = Event::ConversationFlags {
        user: UserId(uuid::Uuid::from_u128(2)),
        conversation: ConversationId(uuid::Uuid::from_u128(1)),
        hidden: true,
        peer_deleted: true,
    };
    let messages = notifications(&[event], None);
    let mut pinned = vec![0x42, 0x16, 0x0a, 0x10];
    pinned.extend([0; 15]);
    pinned.extend([1, 0x10, 0x01, 0x18, 0x01]);
    assert_eq!(messages[0].1, pinned, "the bytes from before audit");
}

#[tokio::test]
async fn audit_on_offers_the_capability_and_the_own_status() {
    let on = world(Some(audit_on()));
    let alice = on.person().await;
    let identified = on.identify(&alice).await;
    let offered = i32::from(v1::Capability::AuditDisclosure);
    assert!(identified.capabilities.contains(&offered));
    let status = v1::AuditSelf {
        enabled: true,
        opt_out_available: true,
        opted_out: false,
        agent_arguments: false,
    };
    assert_eq!(identified.audit, Some(status));
}

#[tokio::test]
async fn requests_that_start_a_conversation_carry_the_notice() {
    let on = world(Some(audit_on()));
    let (alice, bob) = (on.person().await, on.person().await);
    let response::Body::Contact(asked) = on.contact_request(&alice, &bob).await else {
        panic!("not a contact");
    };
    assert_eq!(
        (asked.state(), asked.audit),
        (ContactState::RequestedOut, None)
    );
    let response::Body::Contacts(listed) = on.ask(&bob, contacts()).await else {
        panic!("not contacts");
    };
    assert_eq!(
        listed.contacts[0].audit,
        Some(recorded()),
        "before accepting"
    );
    let response::Body::Contact(accepted) = on.contact_request(&bob, &alice).await else {
        panic!("not a contact");
    };
    assert_eq!(accepted.audit, Some(recorded()));
    let response::Body::DirectOpened(opened) = on.ask(&alice, open(&bob)).await else {
        panic!("not opened");
    };
    assert_eq!(opened.audit, Some(recorded()), "before the first message");
    let response::Body::Conversations(listed) = on.ask(&bob, list()).await else {
        panic!("not a listing");
    };
    assert_eq!(listed.conversations[0].audit, Some(recorded()));
}

#[tokio::test]
async fn an_invite_carries_the_notice_before_and_after_redeeming() {
    let on = world(Some(audit_on()));
    let (alice, carol) = (on.person().await, on.person().await);
    let create = request::Body::CreateInvite(CreateInvite {
        expires_in_s: 600,
        max_uses: 1,
    });
    let response::Body::Invite(invite) = on.ask(&alice, create).await else {
        panic!("not an invite");
    };
    let preview = request::Body::PreviewInvite(PreviewInvite {
        code: invite.code.clone(),
    });
    let response::Body::InvitePreview(previewed) = on.ask(&carol, preview).await else {
        panic!("not a preview");
    };
    assert_eq!(previewed.user_id, id_bytes(alice.user.0));
    assert_eq!(previewed.audit, Some(recorded()), "before redeeming");
    let redeem = redeem(invite.code, None);
    let response::Body::InviteRedeemed(redeemed) = on.ask(&carol, redeem).await else {
        panic!("not redeemed");
    };
    assert_eq!(redeemed.audit, Some(recorded()));
}

/// The redeem answer carries the notice as of the redeem, not as of the preview.
#[tokio::test]
async fn a_redeem_answers_the_notice_as_of_the_redeem() {
    let on = world(Some(audit_on()));
    let (alice, carol) = (on.person().await, on.person().await);
    let create = request::Body::CreateInvite(CreateInvite {
        expires_in_s: 600,
        max_uses: 1,
    });
    let response::Body::Invite(invite) = on.ask(&alice, create).await else {
        panic!("not an invite");
    };
    let preview = request::Body::PreviewInvite(PreviewInvite {
        code: invite.code.clone(),
    });
    let response::Body::InvitePreview(previewed) = on.ask(&carol, preview).await else {
        panic!("not a preview");
    };
    assert_eq!(previewed.audit, Some(recorded()));
    for person in [&alice, &carol] {
        on.ask(person, opt_out(Some(true))).await;
    }
    let redeem = redeem(invite.code, None);
    let response::Body::InviteRedeemed(redeemed) = on.ask(&carol, redeem).await else {
        panic!("not redeemed");
    };
    let now = v1::AuditDisclosure {
        recorded: false,
        reason: v1::AuditReason::AllOptedOut.into(),
        self_opted_out: true,
        ..recorded()
    };
    assert_eq!(redeemed.audit, Some(now));
}

/// A redeem that confirmed "not recorded" while the chat became recorded is refused with
/// the current notice; confirming that notice then redeems.
#[tokio::test]
async fn a_redeem_with_an_outdated_confirmation_is_refused_with_the_notice() {
    let on = world(Some(audit_on()));
    let (alice, carol) = (on.person().await, on.person().await);
    for person in [&alice, &carol] {
        on.ask(person, opt_out(Some(true))).await;
    }
    let create = request::Body::CreateInvite(CreateInvite {
        expires_in_s: 600,
        max_uses: 1,
    });
    let response::Body::Invite(invite) = on.ask(&alice, create).await else {
        panic!("not an invite");
    };
    on.ask(&alice, opt_out(Some(false))).await;
    let refused = on
        .request(&carol, redeem(invite.code.clone(), Some(false)))
        .await;
    let error = error_from_status(&refused.unwrap_err());
    assert_eq!(error.code(), ErrorCode::AuditNoticeChanged);
    assert_eq!(error.request_id, Some(7));
    let now = v1::AuditDisclosure {
        self_opted_out: true,
        ..recorded()
    };
    assert_eq!(error.audit, Some(now));
    let redeemed = on.ask(&carol, redeem(invite.code, Some(true))).await;
    assert!(matches!(redeemed, response::Body::InviteRedeemed(_)));
}

#[tokio::test]
async fn the_opt_out_request_answers_the_status_or_is_refused() {
    let on = world(Some(audit_on()));
    let alice = on.person().await;
    let response::Body::AuditOptOut(status) = on.ask(&alice, opt_out(Some(true))).await else {
        panic!("not a status");
    };
    assert!(status.enabled && status.opt_out_available && status.opted_out);
    let response::Body::AuditOptOut(read) = on.ask(&alice, opt_out(None)).await else {
        panic!("not a status");
    };
    assert_eq!(read, status);

    let disallowed = world(Some(AuditConfig {
        enabled: true,
        ..AuditConfig::default()
    }));
    let bob = disallowed.person().await;
    let refused = disallowed.request(&bob, opt_out(Some(true))).await;
    let error = error_from_status(&refused.unwrap_err());
    assert_eq!(
        (error.code(), error.request_id),
        (ErrorCode::NotAllowed, Some(7))
    );
}

#[test]
fn audit_flags_become_a_conversation_flags_notification() {
    let (user, conversation) = (UserId::new(), ConversationId::new());
    let audit = AuditDisclosure {
        recorded: false,
        retention_days: 90,
        reason: AuditReason::NoAgent,
        self_opted_out: true,
    };
    let event = Event::AuditFlags {
        user,
        conversation,
        hidden: true,
        peer_deleted: false,
        audit,
    };
    let messages = notifications(&[event], None);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, push_proto::notify_channel(user.0));
    let notification = Notification::decode(messages[0].1.as_slice()).unwrap();
    let expected = v1::ConversationFlags {
        conversation_id: id_bytes(conversation.0),
        hidden: true,
        peer_deleted: false,
        audit: Some(v1::AuditDisclosure {
            recorded: false,
            retention_days: 90,
            reason: v1::AuditReason::NoAgent.into(),
            self_opted_out: true,
        }),
    };
    assert_eq!(notification.kind, Some(Kind::ConversationFlags(expected)));
    let reasons = [
        AuditReason::MemberAudited,
        AuditReason::AllOptedOut,
        AuditReason::AuditOff,
    ];
    let wired = reasons.map(|reason| super::wire(&AuditDisclosure { reason, ..audit }).reason());
    let expected = [
        v1::AuditReason::MemberAudited,
        v1::AuditReason::AllOptedOut,
        v1::AuditReason::AuditOff,
    ];
    assert_eq!(wired, expected);
}

fn redeem(code: String, confirmed_recorded: Option<bool>) -> request::Body {
    request::Body::RedeemInvite(RedeemInvite {
        code,
        confirmed_recorded,
    })
}

/// Only the agent of a session is told that it may say so, so nobody else tries.
#[tokio::test]
async fn a_session_is_offered_to_tell_an_end_of_work() {
    let world = world(None);
    let (owner, session, agent) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let computer = push_domain::ComputerId::new();
    let enrolled = world
        .svc
        .enroll_session_agent(owner.user, session.user, computer);
    enrolled.await.unwrap();
    let enrolled = world.svc.enroll_agent(owner.user, agent.user).await;
    enrolled.unwrap();
    let offered = i32::from(v1::Capability::WorkFinished);
    for (person, is_offered) in [(&session, true), (&agent, false), (&owner, false)] {
        let identified = world.identify(person).await;
        assert_eq!(identified.capabilities.contains(&offered), is_offered);
        let finished = request::Body::WorkFinished(v1::WorkFinished::default());
        let answer = world.ask(person, finished).await;
        assert_eq!(answer, response::Body::Done(v1::Done {}));
    }
}
