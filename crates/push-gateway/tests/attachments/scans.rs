//! Content scans through the gateway: a file waits for its verdict, the verdict reaches both
//! sides' connections live, and downloads answer by the state of the scan.

use futures_util::stream::TryStreamExt as _;
use push_domain::{BlobStore, ByteStream};
use push_message_svc::{AttachmentBytes, ScanConfig, ScanWorker, Scanner, Verdict};

use super::downloads::link_to;
use super::*;

/// A scanner that gives every file one verdict.
struct Always(Verdict);

#[async_trait::async_trait]
impl Scanner for Always {
    async fn scan(&self, _id: AttachmentId, body: ByteStream) -> Verdict {
        match body.try_collect::<Vec<_>>().await {
            Ok(_) => self.0,
            Err(_) => Verdict::Error,
        }
    }
}

fn hook() -> ScanConfig {
    let files = FilesConfig::from_lookup(&|name| match name {
        "PUSH_ATTACHMENT_FILES_ENABLED" => Some("true".to_owned()),
        "PUSH_ATTACHMENT_SCAN_MODE" => Some("hook".to_owned()),
        "PUSH_ATTACHMENT_SCAN_URL" => Some("https://scanner.invalid/scan".to_owned()),
        _ => None,
    });
    files.unwrap().scan
}

async fn scanning_stack() -> Stack {
    stack_with(true, 60, |settings| settings.files.scan = hook()).await
}

async fn scan_all(stack: &Stack, verdict: Verdict) {
    let store = stack.messaging.attachment_store().clone();
    let bytes = AttachmentBytes::new(Arc::new(store), None, None, 1 << 20, false, false).unwrap();
    let worker = ScanWorker::new(
        Arc::clone(&stack.messaging),
        bytes,
        Arc::new(Always(verdict)),
        hook(),
    );
    assert_eq!(worker.work().await, Ok(1));
}

/// Waits for the next `Deliver` of `socket` that carries a file in `state`.
async fn deliver_in(socket: &mut Socket, state: v1::ScanState) -> Deliver {
    let in_state = |frame: &Body| match frame {
        Body::Deliver(deliver) => deliver.attachments.iter().any(|a| a.scan_state() == state),
        _ => false,
    };
    let Body::Deliver(deliver) = wait_for(socket, in_state).await else {
        unreachable!();
    };
    deliver
}

#[tokio::test]
async fn a_pending_file_answers_409_and_a_clean_verdict_opens_it_and_tells_both_sides() {
    let stack = scanning_stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let both = [Capability::Attachments, Capability::FileAttachments];
    let mut alice_socket = ready(&stack, alice, alice_device, &both).await;
    let mut bob_socket = ready(&stack, bob, bob_device, &both).await;
    let bytes = pdf(3);
    let sent = upload_file(
        &stack,
        (alice, alice_device),
        Some(digest_header(&bytes)),
        &bytes,
    )
    .await;
    let body: serde_json::Value = sent.json().await.unwrap();
    let file: Uuid = body["attachment_id"].as_str().unwrap().parse().unwrap();
    send(&mut alice_socket, message(&conversation, "see", &[file])).await;
    let waiting = deliver_in(&mut bob_socket, v1::ScanState::Pending).await;
    let link = link_to(&mut bob_socket, waiting.message_id.clone(), file).await;

    let early = reqwest::get(stack.url(&link)).await.unwrap();
    let (status, error, _) = refusal_of(early).await;
    assert_eq!((status, error.as_str()), (409, "scan_pending"));
    scan_all(&stack, Verdict::Clean).await;

    for socket in [&mut bob_socket, &mut alice_socket] {
        let update = deliver_in(socket, v1::ScanState::Clean).await;
        assert_eq!(update.seq, waiting.seq, "the same entry, in its new state");
    }
    let fetched = reqwest::get(stack.url(&link)).await.unwrap();
    assert_eq!(fetched.status(), 200);
    assert_eq!(fetched.bytes().await.unwrap(), bytes);
    stack.stop().await;
}

#[tokio::test]
async fn an_infected_file_answers_403_loses_its_bytes_and_old_clients_read_it_as_blocked() {
    let stack = scanning_stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_new) = person(&stack).await;
    let bob_old = another_device(&stack, bob).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let both = [Capability::Attachments, Capability::FileAttachments];
    let mut alice_socket = ready(&stack, alice, alice_device, &both).await;
    let mut new_socket = ready(&stack, bob, bob_new, &both).await;
    let mut old_socket = ready(&stack, bob, bob_old, &[]).await;
    let bytes = pdf(2);
    let sent = upload_file(
        &stack,
        (alice, alice_device),
        Some(digest_header(&bytes)),
        &bytes,
    )
    .await;
    let body: serde_json::Value = sent.json().await.unwrap();
    let file: Uuid = body["attachment_id"].as_str().unwrap().parse().unwrap();
    send(&mut alice_socket, message(&conversation, "see", &[file])).await;
    let waiting = deliver_in(&mut new_socket, v1::ScanState::Pending).await;
    let link = link_to(&mut new_socket, waiting.message_id.clone(), file).await;
    assert!(deliver(&mut old_socket).await.body.is_some());

    scan_all(&stack, Verdict::Infected).await;

    let blocked = deliver_in(&mut alice_socket, v1::ScanState::Quarantined).await;
    assert_eq!(blocked.attachments[0].file_name, "Q3 report.pdf");
    deliver_in(&mut new_socket, v1::ScanState::Quarantined).await;
    let text = deliver(&mut old_socket).await;
    assert!(text.attachments.is_empty());
    assert_eq!(
        text.body.as_deref(),
        Some(&b"[file blocked: Q3 report.pdf] see"[..])
    );
    let refused = reqwest::get(stack.url(&link)).await.unwrap();
    let (status, error, _) = refusal_of(refused).await;
    assert_eq!((status, error.as_str()), (403, "blocked_content"));
    let store = stack.messaging.attachment_store();
    let kept = BlobStore::get(store, AttachmentId(file), None).await;
    assert!(kept.unwrap().is_none(), "no retention: the bytes are gone");
    stack.stop().await;
}
