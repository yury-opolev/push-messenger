//! What a download says and does: its headers, the check of the stored bytes and the blocklist.

use super::*;

/// The download link that `socket`'s user gets for `attachment` of the message `message_id`.
async fn link_to(socket: &mut Socket, message_id: Vec<u8>, attachment: Uuid) -> String {
    let link = request::Body::AttachmentLink(v1::AttachmentLink {
        message_id,
        attachment_id: id_bytes(attachment),
    });
    let Body::Response(v1::Response {
        body: Some(response::Body::AttachmentLink(link)),
        ..
    }) = request(socket, 1, link).await
    else {
        panic!("no link");
    };
    link.url
}

/// Waits for the ack of alice's send and returns the id of the message.
async fn acked(socket: &mut Socket) -> Vec<u8> {
    let Body::SendAck(SendAck { message_id, .. }) =
        wait_for(socket, |frame| matches!(frame, Body::SendAck(_))).await
    else {
        unreachable!();
    };
    message_id
}

/// Alice sends `bytes` as a file named "Q3 report.pdf" to bob, who gets a link to it.
async fn file_link(stack: &Stack, bytes: &[u8]) -> (String, Uuid) {
    let (alice, alice_device) = person(stack).await;
    let (bob, bob_device) = person(stack).await;
    let conversation = direct_chat(stack, alice, bob).await;
    let both = [Capability::Attachments, Capability::FileAttachments];
    let mut alice_socket = ready(stack, alice, alice_device, &both).await;
    let mut bob_socket = ready(stack, bob, bob_device, &both).await;
    let digest = Some(digest_header(bytes));
    let sent = upload_file(stack, (alice, alice_device), digest, bytes).await;
    let body: serde_json::Value = sent.json().await.unwrap();
    let file: Uuid = body["attachment_id"].as_str().unwrap().parse().unwrap();
    send(&mut alice_socket, message(&conversation, "see", &[file])).await;
    let message_id = acked(&mut alice_socket).await;
    (link_to(&mut bob_socket, message_id, file).await, file)
}

#[tokio::test]
async fn download_of_a_file_is_an_attachment_with_its_digest_and_no_caching() {
    let stack = stack(true, 60).await;
    let bytes = pdf(3);
    let (url, _) = file_link(&stack, &bytes).await;

    let fetched = reqwest::get(stack.url(&url)).await.unwrap();

    assert_eq!(fetched.status(), 200);
    let headers = fetched.headers().clone();
    let header = |name: &str| headers[name].to_str().unwrap().to_owned();
    assert_eq!(
        header("content-disposition"),
        "attachment; filename=\"Q3 report.pdf\"; filename*=UTF-8''Q3%20report.pdf"
    );
    assert_eq!(header("content-type"), "application/pdf");
    assert_eq!(header("x-content-type-options"), "nosniff");
    assert_eq!(
        header("content-security-policy"),
        "sandbox; default-src 'none'"
    );
    assert_eq!(header("cache-control"), "private, no-store");
    assert_eq!(header("cross-origin-resource-policy"), "same-site");
    assert_eq!(header("content-digest"), digest_header(&bytes));
    assert_eq!(header("repr-digest"), digest_header(&bytes));
    assert_eq!(fetched.bytes().await.unwrap(), bytes);
    stack.stop().await;
}

#[tokio::test]
async fn download_by_head_answers_with_the_headers_and_no_body() {
    let stack = stack(true, 60).await;
    let bytes = pdf(3);
    let (url, _) = file_link(&stack, &bytes).await;

    let fetched = reqwest::Client::new()
        .head(stack.url(&url))
        .send()
        .await
        .unwrap();

    assert_eq!(fetched.status(), 200);
    assert_eq!(fetched.headers()["content-digest"], digest_header(&bytes));
    assert!(fetched.bytes().await.unwrap().is_empty());
    stack.stop().await;
}

#[tokio::test]
async fn download_of_an_image_stays_inline_and_carries_its_digest() {
    let stack = stack(true, 60).await;
    let (alice, device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut alice_socket = ready(&stack, alice, device, &[Capability::Attachments]).await;
    let mut bob_socket = ready(&stack, bob, bob_device, &[Capability::Attachments]).await;
    let image = uploaded(&stack, alice, device, png(16)).await;
    send(&mut alice_socket, message(&conversation, "look", &[image])).await;
    let message_id = acked(&mut alice_socket).await;
    let url = link_to(&mut bob_socket, message_id, image).await;

    let fetched = reqwest::get(stack.url(&url)).await.unwrap();
    let headers = fetched.headers().clone();
    let bytes = fetched.bytes().await.unwrap();

    assert_eq!(headers["content-disposition"], "inline");
    let cache = headers["cache-control"].to_str().unwrap();
    assert!(cache.starts_with("private, max-age="), "{cache}");
    let digest = headers["content-digest"].to_str().unwrap();
    assert_eq!(digest, digest_header(&bytes));
    assert_eq!(headers["repr-digest"], headers["content-digest"]);
    stack.stop().await;
}

#[tokio::test]
async fn download_of_a_tampered_stored_object_is_cut_short() {
    let stack = stack(true, 60).await;
    let bytes = pdf(3);
    let (url, file) = file_link(&stack, &bytes).await;
    let mut forged = bytes.clone();
    forged[12] ^= 0xFF;
    let store = stack.messaging.attachment_store();
    let id = AttachmentId(file);
    push_domain::BlobStore::delete(store, id).await.unwrap();
    let body = Box::pin(futures_util::stream::iter([Ok(forged.clone().into())]));
    push_domain::BlobStore::put(store, id, body, forged.len() as u64)
        .await
        .unwrap();

    let fetched = reqwest::get(stack.url(&url)).await;

    // The held-back last part leaves a short body: the client sees a broken transfer, with or
    // without the head, which hyper sends only with the first body frame.
    if let Ok(response) = fetched {
        assert!(response.bytes().await.is_err(), "the transfer must break");
    }
    stack.stop().await;
}

#[tokio::test]
async fn download_of_a_hash_blocklisted_after_the_upload_is_forbidden() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    std::fs::write(&path, "").unwrap();
    let blocklist = Arc::new(HashBlocklist::load(&path).unwrap());
    let shared = Arc::clone(&blocklist);
    let stack = stack_with(true, 60, |settings| settings.blocklist = shared).await;
    let bytes = pdf(4);
    let (url, _) = file_link(&stack, &bytes).await;
    assert_eq!(reqwest::get(stack.url(&url)).await.unwrap().status(), 200);

    let hex: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    std::fs::write(&path, hex).unwrap();
    blocklist.reload().unwrap();

    let (status, error, _) = refusal_of(reqwest::get(stack.url(&url)).await.unwrap()).await;
    assert_eq!((status, error.as_str()), (403, "blocked_content"));
    stack.stop().await;
}
