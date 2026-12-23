//! Files in the core against a [`TestBackend`](crate::test_backend::TestBackend), the echo
//! agent and a [`TestMessenger`](crate::messenger::TestMessenger), in paused time: the
//! owner's files as paths in the inbox, contacts' files under the owner's files policy,
//! `send_file`, and what is logged.

use std::path::PathBuf;
use std::time::Duration;

use push_sdk::{ContactState, ConversationId, FileSource, InboundPolicy};
use push_sdk::{ScanState, SdkError};

use super::images_tests::{act, last_prompt};
use super::placing::saving_tests::count;
use super::tests::{Harness, settle};
use crate::actions::{Action, ActionCode, Target};
use crate::messenger::{Call, param, server_error, template};
use crate::test_logs::CapturedLogs;

const REPORT: &[u8] = b"%PDF-1.7 report";

/// The file in the inbox named `name`: its path and content.
fn inbox_file(h: &Harness, name: &str) -> (PathBuf, Vec<u8>) {
    let days: Vec<_> = std::fs::read_dir(h.work.join(".push-inbox"))
        .expect("the inbox was made")
        .flatten()
        .collect();
    assert_eq!(days.len(), 1, "one folder for the day");
    let path = days[0].path().join(name);
    let bytes = std::fs::read(&path).expect("the file was saved");
    (path, bytes)
}

fn send_file(path: &str, to: Target) -> Action {
    Action::SendFile {
        path: path.into(),
        caption: Some("for you".into()),
        to,
    }
}

#[tokio::test(start_paused = true)]
async fn an_owner_s_file_reaches_the_backend_as_a_path_in_the_inbox() {
    let h = Harness::started().await;
    h.messenger
        .owner_sends_files("the report", &[("report.pdf", REPORT, ScanState::Clean)]);
    h.backend.wait_for("prompt", 1).await;
    let (path, bytes) = inbox_file(&h, "report.pdf");
    assert_eq!(bytes, REPORT);
    let prompt = last_prompt(&h);
    assert!(
        prompt.starts_with("prompt the report\n[file from owner: report.pdf → "),
        "{prompt}"
    );
    assert!(prompt.contains(&path.display().to_string()), "{prompt}");
    assert!(prompt.ends_with(", 15 bytes]"), "{prompt}");
    assert!(
        h.backend.images().is_empty(),
        "a file is text, never an image"
    );
}

#[tokio::test(start_paused = true)]
async fn a_file_without_a_caption_still_prompts_the_backend() {
    let h = Harness::started().await;
    h.messenger.owner_sends_files(
        "",
        &[
            ("a.txt", b"one", ScanState::None),
            ("b.txt", b"two", ScanState::None),
        ],
    );
    h.backend.wait_for("prompt", 1).await;
    let prompt = last_prompt(&h);
    assert!(
        prompt.contains("a.txt") && prompt.contains("b.txt"),
        "{prompt}"
    );
    assert_eq!(inbox_file_count(&h), 2);
}

fn inbox_file_count(h: &Harness) -> usize {
    let days = std::fs::read_dir(h.work.join(".push-inbox")).unwrap();
    days.flatten()
        .map(|day| std::fs::read_dir(day.path()).unwrap().count())
        .sum()
}

#[tokio::test(start_paused = true)]
async fn a_pending_file_waits_for_the_scan_and_is_then_taken() {
    let h = Harness::started().await;
    let message = h
        .messenger
        .owner_sends_files("scan me", &[("a.zip", b"PK", ScanState::Pending)]);
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(h.count("prompt"), 0, "nothing reaches the backend yet");
    assert_eq!(
        h.messenger.saves(),
        0,
        "nothing is downloaded while it is pending"
    );
    h.messenger
        .scanned(message.attachments[0].id, ScanState::Clean);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(h.messenger.saves(), 1);
    assert_eq!(inbox_file(&h, "a.zip").1, b"PK");
}

#[tokio::test(start_paused = true)]
async fn a_quarantined_file_is_not_downloaded_and_the_owner_is_told() {
    let h = Harness::started().await;
    h.messenger
        .owner_sends_files("", &[("evil.exe", b"MZ", ScanState::Quarantined)]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(h.messenger.saves(), 0);
    assert!(last_prompt(&h).contains("[file from owner: evil.exe not received (quarantined)]"));
    h.reply_containing("evil.exe was blocked by the server's scan")
        .await;
    assert!(
        !h.work.join(".push-inbox").exists(),
        "no inbox is made for nothing"
    );
}

#[tokio::test(start_paused = true)]
async fn a_scan_that_never_ends_is_given_up_on_and_the_owner_is_told() {
    let h = Harness::started().await;
    h.messenger
        .owner_sends_files("", &[("slow.zip", b"PK", ScanState::Pending)]);
    tokio::time::sleep(Duration::from_secs(130)).await;
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(h.messenger.saves(), 0);
    assert!(last_prompt(&h).contains("not received (still_scanning)"));
    h.reply_containing("slow.zip is still being scanned").await;
}

#[tokio::test(start_paused = true)]
async fn bytes_that_fail_their_checksum_are_refused_and_the_owner_is_told() {
    let h = Harness::started().await;
    h.messenger
        .fail_next("save_attachment", SdkError::Integrity("sha256".into()));
    h.messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Clean)]);
    h.backend.wait_for("prompt", 1).await;
    assert!(last_prompt(&h).contains("not received (integrity_error)"));
    h.reply_containing("a.zip was refused: its bytes did not match its checksum")
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_later_text_waits_for_the_files_ahead_of_it() {
    let h = Harness::started().await;
    let message = h
        .messenger
        .owner_sends_files("first", &[("a.zip", b"PK", ScanState::Pending)]);
    settle().await;
    h.messenger.owner_says("second");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(h.count("prompt"), 0, "the text waits behind the file");
    h.messenger
        .scanned(message.attachments[0].id, ScanState::Clean);
    h.backend.wait_for("prompt", 1).await;
    let prompt = last_prompt(&h);
    assert!(
        prompt.find("first").unwrap() < prompt.find("second").unwrap(),
        "{prompt}"
    );
}

#[tokio::test(start_paused = true)]
async fn images_and_files_of_one_message_each_go_their_way() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    let png = crate::images::tests::png();
    h.messenger.sends_mixed(
        h.messenger.owner_id(),
        "both",
        &[("image/png", png)],
        &[("a.txt", b"one", ScanState::None)],
    );
    h.backend.wait_for("prompt", 1).await;
    settle().await;
    assert_eq!(h.backend.images().len(), 1, "the image goes as an image");
    assert_eq!(inbox_file(&h, "a.txt").1, b"one");
    assert!(last_prompt(&h).contains("[file from owner: a.txt → "));
}

/// The file is there first: it waits for the picture of the same message.
#[tokio::test(start_paused = true)]
async fn a_file_and_a_slow_picture_of_one_message_arrive_together() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger.next_images_scan(ScanState::Pending);
    let message = h.messenger.sends_mixed(
        h.messenger.owner_id(),
        "both",
        &[("image/png", crate::images::tests::png())],
        &[("a.txt", b"one", ScanState::None)],
    );
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(inbox_file(&h, "a.txt").1, b"one");
    assert_eq!(h.count("prompt"), 0, "the file waits for the picture");
    for attachment in &message.attachments {
        h.messenger.scanned(attachment.id, ScanState::Clean);
    }
    h.backend.wait_for("prompt", 1).await;
    settle().await;
    assert_eq!(h.count("prompt") + h.count("steer"), 1);
    assert!(last_prompt(&h).contains("[file from owner: a.txt → "));
    assert_eq!(h.backend.images().len(), 1);
}

/// The picture has no text of its own: what follows is one blank line away.
#[tokio::test(start_paused = true)]
async fn a_text_after_a_file_and_a_picture_follows_one_blank_line() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger.next_images_scan(ScanState::Pending);
    let message = h.messenger.sends_mixed(
        h.messenger.owner_id(),
        "both",
        &[("image/png", crate::images::tests::png())],
        &[("a.txt", b"one", ScanState::None)],
    );
    h.messenger.owner_says("what is it?");
    settle().await;
    for attachment in &message.attachments {
        h.messenger.scanned(attachment.id, ScanState::Clean);
    }
    h.backend.wait_for("prompt", 1).await;
    let prompt = last_prompt(&h);
    assert!(prompt.contains("]\n\nwhat is it?"), "{prompt:?}");
}

#[tokio::test(start_paused = true)]
async fn files_with_the_same_name_are_kept_under_numbered_names() {
    let h = Harness::started().await;
    h.messenger.owner_sends_files(
        "",
        &[
            ("a.txt", b"one", ScanState::None),
            ("a.txt", b"two", ScanState::None),
            ("README", b"x", ScanState::None),
            ("README", b"y", ScanState::None),
        ],
    );
    h.backend.wait_for("prompt", 1).await;
    for (name, bytes) in [
        ("a.txt", "one"),
        ("a (1).txt", "two"),
        ("README", "x"),
        ("README (1)", "y"),
    ] {
        assert_eq!(inbox_file(&h, name).1, bytes.as_bytes(), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_download_that_never_ends_is_given_up_on_and_the_owner_is_told() {
    let h = Harness::started().await;
    let _stuck = h.messenger.hold_next_download();
    h.messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Clean)]);
    tokio::time::sleep(Duration::from_secs(31 * 60)).await;
    h.backend.wait_for("prompt", 1).await;
    assert!(last_prompt(&h).contains("[file from owner: a file not received (failed)]"));
    h.reply_containing("a file could not be downloaded.").await;
}
/// The echo agent with the inbound policy `Contacts` and the files policy `files`, and an
/// accepted contact `alice`.
async fn echo_with_files_policy(files: Option<InboundPolicy>) -> (Harness, push_sdk::UserId) {
    let mut h = Harness::echo(300);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    if let Some(files) = files {
        h.messenger.set_files_policy(files);
    }
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    h.start();
    settle().await;
    (h, alice)
}

/// The rich replies' texts in `conversation`.
fn replies_in(h: &Harness, conversation: ConversationId) -> Vec<String> {
    h.messenger
        .calls()
        .iter()
        .filter_map(|call| match call {
            Call::SendRich {
                conversation: to,
                body,
                ..
            } if *to == conversation && template(body).starts_with("agent.reply@") => {
                param(body, "text")
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_file_is_dropped_under_the_default_policy_and_they_are_told() {
    let (h, alice) = echo_with_files_policy(None).await;
    let with = h.messenger.conversation_with(alice);
    h.messenger
        .sends_files(alice, "hi", &[("notes.txt", b"hello", ScanState::Clean)]);
    h.messenger
        .wait_until("the echo", |_| {
            replies_in(&h, with)
                .iter()
                .any(|text| text.starts_with("echo: hi"))
        })
        .await;
    let replies = replies_in(&h, with);
    assert!(
        replies
            .iter()
            .any(|text| text.contains("1 file not received")),
        "{replies:?}"
    );
    assert!(
        replies.contains(&"This agent takes files from its owner only.".to_owned()),
        "{replies:?}"
    );
    assert_eq!(h.messenger.saves(), 0, "nothing is downloaded");
    assert!(!h.work.join(".push-inbox").exists());
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_file_without_a_caption_never_reaches_the_backend_by_default() {
    let (h, alice) = echo_with_files_policy(None).await;
    let with = h.messenger.conversation_with(alice);
    h.messenger
        .sends_files(alice, "", &[("notes.txt", b"hello", ScanState::Clean)]);
    h.messenger
        .wait_until("the notice", |_| {
            replies_in(&h, with)
                .iter()
                .any(|text| text.contains("owner only"))
        })
        .await;
    settle().await;
    assert!(
        !replies_in(&h, with)
            .iter()
            .any(|text| text.starts_with("echo"))
    );
    assert_eq!(h.messenger.saves(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_file_is_taken_when_the_files_policy_is_contacts() {
    let (h, alice) = echo_with_files_policy(Some(InboundPolicy::Contacts)).await;
    let with = h.messenger.conversation_with(alice);
    h.messenger
        .sends_files(alice, "hi", &[("notes.txt", b"hello", ScanState::Clean)]);
    h.messenger
        .wait_until("the echo", |_| {
            replies_in(&h, with)
                .iter()
                .any(|text| text.contains("[file from @alice: notes.txt → "))
        })
        .await;
    assert_eq!(inbox_file(&h, "notes.txt").1, b"hello");
}

#[tokio::test(start_paused = true)]
async fn the_files_policy_follows_the_owner_s_changes_and_never_widens_the_inbound_one() {
    let (h, alice) = echo_with_files_policy(None).await;
    let with = h.messenger.conversation_with(alice);
    h.messenger.change_files_policy(InboundPolicy::Contacts);
    settle().await;
    h.messenger
        .sends_files(alice, "", &[("notes.txt", b"hello", ScanState::Clean)]);
    h.messenger
        .wait_until("the echo", |_| {
            replies_in(&h, with)
                .iter()
                .any(|text| text.contains("notes.txt"))
        })
        .await;
    h.messenger.change_inbound(InboundPolicy::OwnerOnly);
    settle().await;
    h.messenger
        .sends_files(alice, "", &[("more.txt", b"x", ScanState::Clean)]);
    h.messenger
        .wait_until("the notice", |_| {
            h.messenger
                .texts()
                .iter()
                .any(|(to, text)| *to == with && text == crate::core::PRIVATE)
        })
        .await;
    assert_eq!(
        h.messenger.saves(),
        1,
        "the inbound policy kept the second file out"
    );
}

#[tokio::test(start_paused = true)]
async fn only_the_owner_s_own_agents_send_files_under_owner_agents() {
    let mut h = Harness::echo(300);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.messenger.set_files_policy(InboundPolicy::OwnerAgents);
    let alice = h.messenger.add_user("alice", false);
    let own = h.messenger.add_agent("own", h.messenger.owner_id());
    for user in [alice, own] {
        h.messenger.set_contact(user, ContactState::Accepted);
    }
    h.start();
    settle().await;
    h.messenger
        .sends_files(alice, "hi", &[("a.txt", b"a", ScanState::Clean)]);
    h.messenger
        .sends_files(own, "hi", &[("b.txt", b"b", ScanState::Clean)]);
    h.messenger
        .wait_until("both echoes", |_| {
            let plain = h.messenger.texts();
            plain.iter().any(|(to, text)| {
                *to == h.messenger.conversation_with(own) && text.contains("b.txt")
            })
        })
        .await;
    assert_eq!(h.messenger.saves(), 1);
    assert_eq!(inbox_file(&h, "b.txt").1, b"b");
}

#[tokio::test(start_paused = true)]
async fn send_file_sends_an_inside_file_to_the_owner_by_default() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    let result = act(&h, send_file("out.log", Target::Owner)).await;
    assert_eq!(result.code, ActionCode::Done, "{result:?}");
    let sent = h.messenger.sent_files();
    assert_eq!(sent.len(), 1);
    let (_, conversation, files, caption) = &sent[0];
    assert_eq!(
        (*conversation, caption.as_str()),
        (h.messenger.conversation(), "for you")
    );
    assert_eq!(files[0].name, "out.log");
    let FileSource::Path(copy) = &files[0].source else {
        panic!("a path");
    };
    assert!(!copy.starts_with(&h.root), "the copy is outside the roots");
    assert_eq!(h.messenger.sent_file_bytes(), [b"log lines".to_vec()]);
    let last = super::tests::peeked(&h).pop().unwrap();
    assert_eq!(last.text, "[file] for you");
}

#[tokio::test(start_paused = true)]
async fn send_file_refuses_paths_outside_the_roots_and_what_is_no_file() {
    let h = Harness::started().await;
    std::fs::write(h.dir().join("secret.txt"), b"secret").unwrap();
    std::fs::write(h.work.join("empty.txt"), b"").unwrap();
    for path in [
        "../../secret.txt",
        h.dir().join("secret.txt").to_str().unwrap(),
    ] {
        let result = act(&h, send_file(path, Target::Owner)).await;
        assert_eq!(result.code, ActionCode::NotAllowed, "{path}: {result:?}");
        assert!(
            result.detail.contains("outside the allowed roots"),
            "{result:?}"
        );
        assert!(!result.detail.contains("secret"), "no path in {result:?}");
    }
    assert_eq!(
        act(&h, send_file("nope.txt", Target::Owner)).await.code,
        ActionCode::NotFound
    );
    assert_eq!(
        act(&h, send_file("empty.txt", Target::Owner)).await.code,
        ActionCode::Failed
    );
    assert!(h.messenger.sent_files().is_empty());
}

#[tokio::test(start_paused = true)]
async fn send_file_refuses_a_symlink_out_of_the_roots() {
    let h = Harness::started().await;
    let target = h.dir().join("secret.txt");
    std::fs::write(&target, b"secret").unwrap();
    let link = h.work.join("innocent.txt");
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&target, &link);
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, &link);
    if linked.is_err() {
        eprintln!("note: this host does not allow file symlinks; skipped");
        return;
    }
    let result = act(&h, send_file("innocent.txt", Target::Owner)).await;
    assert_eq!(result.code, ActionCode::NotAllowed, "{result:?}");
    assert!(h.messenger.sent_files().is_empty());
}

#[tokio::test(start_paused = true)]
async fn send_file_to_a_contact_or_a_group_goes_through_the_same_gates_as_send_message() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    let alice = h.messenger.add_user("alice", false);
    let group = h.messenger.add_group();
    let ok = act(&h, send_file("out.log", Target::Handle("alice".into()))).await;
    assert_eq!(ok.code, ActionCode::Done, "{ok:?}");
    assert_eq!(
        ok.conversation,
        Some(h.messenger.conversation_with(alice).to_string())
    );
    let in_group = act(&h, send_file("out.log", Target::Group(group))).await;
    assert_eq!(in_group.code, ActionCode::Done, "{in_group:?}");
    let elsewhere = act(
        &h,
        send_file("out.log", Target::Group(ConversationId::new())),
    )
    .await;
    assert_eq!(elsewhere.code, ActionCode::NotFound);
    let nobody = act(&h, send_file("out.log", Target::Handle("nobody".into()))).await;
    assert_eq!(nobody.code, ActionCode::NotFound);
    assert_eq!(h.messenger.sent_files().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn send_file_honors_the_owner_s_outgoing_policy() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    h.messenger.add_user("alice", false);
    h.messenger.gate_chats(server_error("not_allowed_by_owner"));
    let off = act(&h, send_file("out.log", Target::Handle("alice".into()))).await;
    assert_eq!(off.code, ActionCode::NotAllowedByOwner, "{off:?}");
    h.messenger.gate_chats(SdkError::Server {
        code: "waiting_for_owner".into(),
        message: String::new(),
        retryable: false,
        retry_after_s: None,
        action_id: Some("act-1".into()),
    });
    let ask = act(&h, send_file("out.log", Target::Handle("alice".into()))).await;
    assert_eq!(ask.code, ActionCode::WaitingForOwner, "{ask:?}");
    assert_eq!(ask.action_id.as_deref(), Some("act-1"));
    assert!(ask.detail.contains("send the file again"), "{ask:?}");
    assert!(h.messenger.sent_files().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_server_s_refusal_of_a_sent_file_is_told_to_the_owner() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("tool.exe"), b"MZ").unwrap();
    h.messenger
        .fail_next("upload", server_error("type_not_allowed"));
    let result = act(&h, send_file("tool.exe", Target::Owner)).await;
    assert_eq!(result.code, ActionCode::Failed, "{result:?}");
    assert!(result.detail.contains("type_not_allowed"), "{result:?}");
    h.reply_containing("refused by the server: its type is not allowed")
        .await;
    let next = act(&h, send_file("tool.exe", Target::Owner)).await;
    assert_eq!(next.code, ActionCode::Done);
}

#[tokio::test(start_paused = true)]
async fn a_failure_to_queue_the_file_is_the_action_s_result() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("big.bin"), b"x").unwrap();
    h.messenger.fail_next(
        "send_files",
        SdkError::Invalid("a file has 1 to 5 bytes".into()),
    );
    let result = act(&h, send_file("big.bin", Target::Owner)).await;
    assert_eq!(result.code, ActionCode::Failed, "{result:?}");
}

#[tokio::test(start_paused = true)]
async fn logs_carry_counts_and_codes_only() {
    let captured = CapturedLogs::start("info");
    let h = Harness::started().await;
    std::fs::write(h.work.join("private-notes.txt"), b"hello").unwrap();
    h.messenger.owner_sends_files(
        "a secret caption",
        &[
            ("secret-plan.pdf", REPORT, ScanState::Clean),
            ("evil-virus.exe", b"MZ", ScanState::Quarantined),
        ],
    );
    h.backend.wait_for("prompt", 1).await;
    act(&h, send_file("private-notes.txt", Target::Owner)).await;
    act(&h, send_file("../../private-notes.txt", Target::Owner)).await;
    let logs = captured.text();
    assert_eq!(count(&captured, "files_received"), 1);
    assert_eq!(count(&captured, "file_refused"), 1);
    for secret in [
        "secret-plan",
        "evil-virus",
        "private-notes",
        "secret caption",
        ".push-inbox",
    ] {
        assert!(!logs.contains(secret), "{secret} in the logs:\n{logs}");
    }
    assert!(logs.contains("\"code\":\"quarantined\""), "{logs}");
}

/// The staged copies of files to send.
fn staged(h: &Harness) -> Vec<PathBuf> {
    let dir = h.dir().join("send-staging");
    let left = std::fs::read_dir(dir).map(|dir| dir.flatten().map(|e| e.path()).collect());
    left.unwrap_or_default()
}

#[tokio::test(start_paused = true)]
async fn a_swap_after_the_tool_returned_still_uploads_the_checked_bytes() {
    let h = Harness::started().await;
    let secret = h.dir().join("secret.txt");
    std::fs::write(&secret, b"secret").unwrap();
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    let result = act(&h, send_file("out.log", Target::Owner)).await;
    assert_eq!(result.code, ActionCode::Done, "{result:?}");
    std::fs::remove_file(h.work.join("out.log")).unwrap();
    let linked = std::fs::hard_link(&secret, h.work.join("out.log"));
    if linked.is_err() {
        std::fs::write(h.work.join("out.log"), b"secret").unwrap();
    }
    let sent = h.messenger.sent_files();
    assert!(matches!(&sent[0].2[0].source, FileSource::Path(p) if !p.starts_with(&h.root)));
    assert_eq!(h.messenger.sent_file_bytes(), [b"log lines".to_vec()]);
}

#[tokio::test(start_paused = true)]
async fn a_file_over_the_servers_limit_is_refused_and_leaves_no_copy() {
    let h = Harness::started().await;
    h.messenger.set_max_file_bytes(4);
    std::fs::write(h.work.join("big.bin"), b"12345").unwrap();
    let result = act(&h, send_file("big.bin", Target::Owner)).await;
    assert_eq!(result.code, ActionCode::Failed, "{result:?}");
    assert!(h.messenger.sent_files().is_empty());
    assert!(staged(&h).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_copy_goes_when_the_message_is_stored_refused_or_never_queued() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    assert_eq!(
        act(&h, send_file("out.log", Target::Owner)).await.code,
        ActionCode::Done
    );
    settle().await;
    assert!(staged(&h).is_empty(), "stored: {:?}", staged(&h));
    h.messenger
        .fail_next("upload", server_error("type_not_allowed"));
    assert_eq!(
        act(&h, send_file("out.log", Target::Owner)).await.code,
        ActionCode::Failed
    );
    h.reply_containing("refused by the server").await;
    assert!(staged(&h).is_empty());
    h.messenger
        .fail_next("send_files", SdkError::Invalid("no".into()));
    assert_eq!(
        act(&h, send_file("out.log", Target::Owner)).await.code,
        ActionCode::Failed
    );
    let nobody = act(&h, send_file("out.log", Target::Handle("nobody".into()))).await;
    assert_eq!(nobody.code, ActionCode::NotFound);
    assert!(staged(&h).is_empty());
}

#[tokio::test(start_paused = true)]
async fn copies_an_earlier_run_left_are_swept_at_start() {
    let mut h = Harness::named("Test");
    std::fs::create_dir_all(h.dir().join("send-staging")).unwrap();
    std::fs::write(h.dir().join("send-staging").join("old"), b"left").unwrap();
    h.start();
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(staged(&h).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_slow_lookup_does_not_hold_the_core() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    h.messenger.add_user("alice", false);
    let release = h.messenger.hold_next("lookup");
    let slow = act(&h, send_file("out.log", Target::Handle("alice".into())));
    tokio::pin!(slow);
    let meanwhile = async {
        h.messenger.owner_says("hello");
        h.backend.wait_for("prompt", 1).await;
    };
    tokio::select! {
        biased;
        _ = &mut slow => panic!("the file was sent while the lookup was held"),
        () = meanwhile => {}
    }
    drop(release);
    assert_eq!(slow.await.code, ActionCode::Done);
}

#[tokio::test(start_paused = true)]
async fn the_loop_guard_still_decides_before_a_file_is_queued() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("out.log"), b"log lines").unwrap();
    let agent = h.messenger.add_user("robot", true);
    h.messenger.set_contact(agent, ContactState::Accepted);
    let first = act(&h, send_file("out.log", Target::Handle("robot".into()))).await;
    assert_eq!(first.code, ActionCode::Done, "{first:?}");
    assert_eq!(h.messenger.sent_files().len(), 1);
}
