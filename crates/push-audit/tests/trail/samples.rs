//! One sample record for each kind, with fixed ids and times.

use push_audit::record::agent::{
    ActionOutcome, ActionTaken, ActionsDropped, CorrelationQuality, LoopPaused, McpCall, McpStatus,
    PermissionDecided, PermissionDecision, Provenance, TurnChanged, TurnPhase,
};
use push_audit::record::backfill::{
    BackfillFinished, BackfillStarted, ConversationBackfilled, MessageBackfilled,
};
use push_audit::record::chat::{
    Attachment, AttachmentAccessed, AttachmentKind, AttachmentProof, AttachmentScanned,
    AttachmentStored, CallDirection, CallEnded, CardAnswer, ContentType, MessageDeleted,
    MessageEdited, MessageSent, ScanState,
};
use push_audit::record::system::{
    AccountDeleted, AgentEnrolled, ComputerChanged, ComputerStep, ConnectedBy, ContactChange,
    ContactChanged, ConversationCreated, ConversationHidden, ConversationKind, ConversationRenamed,
    Decider, Decision, EndedBy, HeldActionDecided, InviteChange, InviteChanged, MembershipChange,
    MembershipChanged, PolicyChanged, PolicyName,
};
use push_audit::record::trail::{
    AccessAction, AccessFilter, ActorFilter, ArchiveUnverified, AttachmentCopyFailed,
    ConfigApplied, FilterMode, KeysDestroyed, OptOutChanged, OutboxQuarantined, RecordingChanged,
    SinkOutage, TrailAccessed,
};
use push_audit::record::{
    Actor, ActorKind, AuditRecord, Body, Correlation, Member, Payload, RecordKind, Sealed,
    SealedBody, Timestamp,
};
use push_audit::{Arguments, Bytes, Destination, Hash, Label};
use serde_json::json;
use uuid::Uuid;

pub fn id(number: u128) -> Uuid {
    Uuid::from_u128(number)
}

pub fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

pub fn label(text: &str) -> Label {
    Label::parse(text).unwrap()
}

pub fn person() -> Actor {
    Actor::person(id(1))
}

pub fn agent() -> Actor {
    Actor {
        device_id: Some(id(3)),
        agent_key_thumbprint: Some("SHA256:agent-key".to_string()),
        ..Actor::agent(id(2), id(1))
    }
}

/// A record by a person in conversation 10, with the given payload.
pub fn record(payload: Payload) -> AuditRecord {
    AuditRecord {
        id: id(100),
        occurred_at: at("2026-12-20T09:30:00.123456Z"),
        client_ts: None,
        actor: person(),
        conversation_id: Some(id(10)),
        members_at_time: None,
        correlation: None,
        config_version: "c0ffee".to_string(),
        policy_version: None,
        body: Body::Plain(payload),
    }
}

fn agent_record(payload: Payload) -> AuditRecord {
    AuditRecord {
        actor: agent(),
        correlation: Some(Correlation {
            correlation_id: id(20),
            turn_id: Some(id(21)),
            trigger_message_id: Some(id(22)),
        }),
        policy_version: Some("p7".to_string()),
        ..record(payload)
    }
}

fn trail_record(payload: Payload) -> AuditRecord {
    AuditRecord {
        actor: Actor::service(),
        conversation_id: None,
        ..record(payload)
    }
}

/// The sample attachment, with what the trail keeps of it.
fn attachment(proof: AttachmentProof) -> Attachment {
    Attachment {
        attachment_id: id(40),
        name: "plan.pdf".to_string(),
        content_type: "application/pdf".to_string(),
        size: 2048,
        proof,
        kind: AttachmentKind::Image,
        scan_state: ScanState::None,
    }
}

/// A file the sender named `report.tar.gz`, in the given scan state.
fn file(proof: AttachmentProof, scan_state: ScanState) -> Attachment {
    Attachment {
        attachment_id: id(41),
        name: "report.tar.gz".to_string(),
        content_type: "application/gzip".to_string(),
        size: 4096,
        proof,
        kind: AttachmentKind::File,
        scan_state,
    }
}

fn chat_samples() -> Vec<AuditRecord> {
    vec![
        AuditRecord {
            client_ts: Some(at("2026-12-20T09:29:59.000000Z")),
            members_at_time: Some(vec![
                Member {
                    id: id(1),
                    kind: ActorKind::Person,
                    role: Some("owner".to_string()),
                },
                Member {
                    id: id(2),
                    kind: ActorKind::Agent,
                    role: None,
                },
            ]),
            ..record(Payload::MessageSent(MessageSent {
                message_id: id(30),
                client_msg_id: Some(id(31)),
                content_type: ContentType::Text,
                body: Some("hello".to_string()),
                answer: None,
                attachments: vec![attachment(AttachmentProof::Hash(Hash([7; 32])))],
            }))
        },
        agent_record(Payload::MessageSent(MessageSent {
            message_id: id(32),
            client_msg_id: None,
            content_type: ContentType::Answer,
            body: None,
            answer: Some(CardAnswer {
                card_message_id: id(33),
                option_ids: vec!["yes".to_string()],
            }),
            attachments: Vec::new(),
        })),
        record(Payload::MessageEdited(MessageEdited {
            message_id: id(30),
            previous_body: Some("hello".to_string()),
            body: Some("hello again".to_string()),
        })),
        record(Payload::MessageDeleted(MessageDeleted {
            message_id: id(30),
            erased_body: Some("hello again".to_string()),
            erased_attachments: vec![attachment(AttachmentProof::Metadata)],
        })),
        record(Payload::AttachmentStored(AttachmentStored {
            message_id: id(30),
            attachment: attachment(AttachmentProof::Bytes {
                sha256: Hash([7; 32]),
                object: "attachments/40".to_string(),
            }),
        })),
        agent_record(Payload::AttachmentAccessed(AttachmentAccessed {
            message_id: id(30),
            attachment_id: id(40),
        })),
        record(Payload::CallEnded(CallEnded {
            call_id: id(50),
            peer: id(2),
            direction: CallDirection::Outgoing,
            started_at: at("2026-12-20T09:00:00.000000Z"),
            answered_at: Some(at("2026-12-20T09:00:05.000000Z")),
            ended_at: at("2026-12-20T09:10:05.000000Z"),
            duration_s: 600,
            outcome: label("completed"),
            started_by_agent: false,
        })),
        record(Payload::MessageBackfilled(MessageBackfilled {
            message_id: id(34),
            content_type: ContentType::Text,
            body: Some("older".to_string()),
            answer: None,
            attachments: vec![attachment(AttachmentProof::Hash(Hash([7; 32])))],
            stored_sent_at: Some(at("2026-01-05T08:00:00.000000Z")),
            edited: true,
        })),
        record(Payload::MessageBackfilled(MessageBackfilled {
            message_id: id(35),
            content_type: ContentType::Rich,
            body: None,
            answer: None,
            attachments: Vec::new(),
            stored_sent_at: None,
            edited: false,
        })),
    ]
}

fn system_samples() -> Vec<AuditRecord> {
    vec![
        record(Payload::ConversationCreated(ConversationCreated {
            conversation_kind: ConversationKind::Group,
            title: Some("Team".to_string()),
        })),
        record(Payload::ConversationRenamed(ConversationRenamed {
            title: Some("Team two".to_string()),
        })),
        record(Payload::MembershipChanged(MembershipChanged {
            change: MembershipChange::Added,
            members: vec![id(2)],
            role: None,
        })),
        record(Payload::ConversationHidden(ConversationHidden {
            hidden: true,
            automatic: false,
        })),
        record(Payload::ContactChanged(ContactChanged {
            peer: id(2),
            change: ContactChange::Accepted,
            decided_by: None,
            automatic: false,
            invite_id: None,
        })),
        record(Payload::ContactChanged(ContactChanged {
            peer: id(2),
            change: ContactChange::Removed,
            decided_by: Some(Decider::Owner),
            automatic: true,
            invite_id: Some(id(70)),
        })),
        record(Payload::InviteChanged(InviteChanged {
            invite_id: id(70),
            change: InviteChange::Issued,
            expires_at: Some(at("2026-12-21T09:30:00.000000Z")),
            max_uses: Some(3),
        })),
        record(Payload::PolicyChanged(PolicyChanged {
            subject: id(2),
            policy: PolicyName::Outgoing,
            value: "ask".to_string(),
            policy_version: "p7".to_string(),
        })),
        record(Payload::AgentEnrolled(AgentEnrolled {
            agent: id(2),
            owner: id(1),
            key_thumbprint: Some("SHA256:agent-key".to_string()),
            computer_id: None,
        })),
        record(Payload::AccountDeleted(AccountDeleted {
            account: id(2),
            account_kind: ActorKind::Agent,
            owner: Some(id(1)),
        })),
        record(Payload::HeldActionDecided(HeldActionDecided {
            action_id: id(60),
            decision: Decision::Approved,
            approver: id(1),
        })),
        record(Payload::ConversationBackfilled(ConversationBackfilled {
            conversation_kind: ConversationKind::Group,
            title: Some("Team".to_string()),
            stored_created_at: Some(at("2026-01-04T08:00:00.000000Z")),
        })),
    ]
}

fn agent_samples() -> Vec<AuditRecord> {
    vec![
        agent_record(Payload::TurnChanged(TurnChanged {
            phase: TurnPhase::Started,
            provenance: Some(Provenance {
                backend_name: label("example-backend"),
                backend_version: label("1.4.0"),
                model: None,
                bridge_version: Some(label("0.9.0")),
                tray_version: None,
            }),
            error: None,
        })),
        agent_record(Payload::TurnChanged(TurnChanged {
            phase: TurnPhase::Failed,
            provenance: None,
            error: Some(label("backend_exited")),
        })),
        agent_record(Payload::ActionTaken(ActionTaken {
            action_id: id(60),
            action: label("send_message"),
            target: Some(id(11)),
            arguments: Some(Arguments::redacted(json!({ "text": "hi", "weight": 0.5 }))),
            arguments_refused: false,
            outcome: ActionOutcome::Held,
            reason: Some(label("needs_owner_approval")),
            result_status: None,
            result_size: None,
            duration_ms: Some(12),
        })),
        agent_record(Payload::McpCall(McpCall {
            connection: label("files"),
            destination: Destination::parse("https://mcp.example.com:8443/rpc").unwrap(),
            method: label("tools/call"),
            tool: Some(label("read_file")),
            arguments: Some(Arguments::redacted(json!({ "path": "notes.txt" }))),
            arguments_refused: false,
            status: McpStatus::Ok,
            error_code: None,
            result_size: Some(512),
            duration_ms: 40,
            correlation: CorrelationQuality::Ambiguous,
            candidate_turns: vec![id(21), id(23)],
        })),
        agent_record(Payload::PermissionDecided(PermissionDecided {
            request: label("run_command"),
            decision: PermissionDecision::Denied,
            approver: Some(id(1)),
            opened_at: None,
        })),
        agent_record(Payload::LoopPaused(LoopPaused {
            reason: label("agent_turns"),
        })),
        agent_record(Payload::ActionsDropped(ActionsDropped {
            buffer_full: 3,
            not_member: 1,
        })),
    ]
}

fn trail_samples() -> Vec<AuditRecord> {
    vec![
        trail_record(Payload::ConfigApplied(ConfigApplied {
            settings: json!({ "enabled": true, "retention": { "days": 365 } }),
            previous_version: None,
        })),
        record(Payload::RecordingChanged(RecordingChanged {
            recorded: true,
            reason: label("member_audited"),
            retention_days: 365,
        })),
        record(Payload::OptOutChanged(OptOutChanged {
            subject: id(1),
            opted_out: false,
        })),
        trail_record(Payload::SinkOutage(SinkOutage {
            started_at: at("2026-12-20T01:00:00.000000Z"),
            ended_at: Some(at("2026-12-20T01:05:00.000000Z")),
            buffered: 120,
            refused: 0,
        })),
        AuditRecord {
            actor: Actor {
                client_ip: Some("192.0.2.4".to_string()),
                ..person()
            },
            conversation_id: None,
            ..record(Payload::TrailAccessed(TrailAccessed {
                action: AccessAction::Export,
                filter: Some(AccessFilter {
                    conversation_id: Some(id(10)),
                    actor: Some(ActorFilter {
                        id: id(2),
                        mode: FilterMode::Both,
                    }),
                    from_day: "2026-12-01".parse().unwrap(),
                    to_day: "2026-12-19".parse().unwrap(),
                }),
                records: Some(42),
                target: Some("/var/push-audit-exports/case-1".to_string()),
                export_id: None,
            }))
        },
        trail_record(Payload::KeysDestroyed(KeysDestroyed {
            subject: id(2),
            months: vec!["2026-11".to_string(), "2026-12".to_string()],
            reason: label("erasure_request"),
        })),
        trail_record(Payload::ArchiveUnverified(ArchiveUnverified {
            backend: label("file"),
            reason: label("unlocked_override"),
        })),
        trail_record(Payload::OutboxQuarantined(OutboxQuarantined {
            outbox_id: 4711,
            reason: label("invalid_json"),
        })),
        admin_record(AccessAction::Status),
        admin_record(AccessAction::RebuildLedger),
        trail_record(Payload::AttachmentCopyFailed(AttachmentCopyFailed {
            attachment_id: id(40),
            object: "attachments/2026-12-20/00000000-0000-0000-0000-000000000028".to_string(),
            reason: label("source_missing"),
        })),
        trail_record(Payload::BackfillStarted(BackfillStarted {
            cutoff: at("2026-12-20T09:30:00.123456Z"),
        })),
        trail_record(Payload::BackfillFinished(BackfillFinished {
            cutoff: at("2026-12-20T09:30:00.123456Z"),
            conversations: 3,
            messages: 120,
        })),
    ]
}

/// An admin who signed in with the operator token and used an action that has no filter.
fn admin_record(action: AccessAction) -> AuditRecord {
    AuditRecord {
        actor: Actor {
            client_ip: Some("192.0.2.9".to_string()),
            ..Actor::admin(Uuid::nil(), "operator-token")
        },
        conversation_id: None,
        ..record(Payload::TrailAccessed(TrailAccessed {
            action,
            filter: None,
            records: None,
            target: None,
            export_id: None,
        }))
    }
}

/// An owner stopped their agent's chat with a person, and allowed it again.
fn stop_samples() -> Vec<AuditRecord> {
    [ContactChange::Stopped, ContactChange::Allowed]
        .map(|change| AuditRecord {
            actor: agent(),
            conversation_id: None,
            ..record(Payload::ContactChanged(ContactChanged {
                peer: id(4),
                change,
                decided_by: Some(Decider::Owner),
                automatic: false,
                invite_id: None,
            }))
        })
        .to_vec()
}

fn sealed_sample() -> AuditRecord {
    AuditRecord {
        body: Body::Sealed(SealedBody {
            kind: RecordKind::MessageSent,
            sealed: Sealed {
                key_id: "user-1/2026-12".to_string(),
                nonce: Bytes(vec![1; 12]),
                ciphertext: Bytes(vec![2, 3, 4]),
            },
        }),
        ..record(Payload::ConversationHidden(ConversationHidden {
            hidden: false,
            automatic: true,
        }))
    }
}

fn sent_with(message: u128, attachment: Attachment) -> AuditRecord {
    record(Payload::MessageSent(MessageSent {
        message_id: id(message),
        client_msg_id: None,
        content_type: ContentType::Text,
        body: None,
        answer: None,
        attachments: vec![attachment],
    }))
}

/// Files in each mode, and a scan verdict. They come after the sealed record so the lines
/// pinned before files existed stay as they were.
fn file_samples() -> Vec<AuditRecord> {
    let hash = Hash([8; 32]);
    let copy = AttachmentProof::Bytes {
        sha256: hash,
        object: "attachments/2026-12-20/41".to_string(),
    };
    vec![
        sent_with(36, file(AttachmentProof::Metadata, ScanState::None)),
        sent_with(37, file(AttachmentProof::Hash(hash), ScanState::Pending)),
        record(Payload::AttachmentStored(AttachmentStored {
            message_id: id(37),
            attachment: file(copy, ScanState::Clean),
        })),
        record(Payload::AttachmentScanned(AttachmentScanned {
            attachment_id: id(41),
            scan_state: ScanState::Quarantined,
        })),
    ]
}

/// Every sample: at least one for each kind, the sealed record, then the file samples.
pub fn samples() -> Vec<AuditRecord> {
    let mut all = chat_samples();
    all.extend(system_samples());
    all.extend(agent_samples());
    all.extend(trail_samples());
    all.extend(stop_samples());
    all.push(sealed_sample());
    all.extend(file_samples());
    all.extend(computer_samples());
    all
}

fn computer_samples() -> Vec<AuditRecord> {
    let changed = |change, name: Option<&str>| ComputerChanged {
        computer_id: id(80),
        owner: id(1),
        change,
        key_thumbprint: "computer-key".to_string(),
        name: name.map(str::to_string),
        connected_by: None,
        ended_by: None,
    };
    vec![
        record(Payload::ComputerChanged(ComputerChanged {
            connected_by: Some(ConnectedBy::Browser),
            ..changed(ComputerStep::Connected, Some("Desk"))
        })),
        record(Payload::ComputerChanged(ComputerChanged {
            ended_by: Some(EndedBy::Computer),
            ..changed(ComputerStep::Disconnected, None)
        })),
        AuditRecord {
            actor: Actor::admin(Uuid::nil(), "operator-token"),
            ..record(Payload::ComputerChanged(ComputerChanged {
                ended_by: Some(EndedBy::Operator),
                ..changed(ComputerStep::Disconnected, None)
            }))
        },
    ]
}
