//! Resumable uploads over HTTP: a file goes up in chunks, a chunk that fails is sent again,
//! and a file that does not match its digest is stored nowhere.

use super::*;

const CHUNK: u64 = 16;

/// A stack whose chunks are [`CHUNK`] bytes.
async fn small_chunks(tweak: impl FnOnce(&mut AttachmentSettings)) -> Stack {
    stack_with(true, 60, |settings| {
        settings.files.sessions.chunk_bytes = CHUNK;
        tweak(settings);
    })
    .await
}

fn header(response: &reqwest::Response, name: &str) -> String {
    response.headers()[name].to_str().unwrap().to_owned()
}

/// Opens a session for `bytes`, declared under `digest`, and returns its path.
async fn open(stack: &Stack, who: (Uuid, Uuid), bytes: &[u8], digest: String) -> reqwest::Response {
    reqwest::Client::new()
        .post(stack.url("/v1/attachments/uploads"))
        .bearer_auth(stack.token(who.0, who.1))
        .header("content-disposition", "attachment; filename=\"report.pdf\"")
        .header("content-digest", digest)
        .header("upload-length", bytes.len())
        .send()
        .await
        .unwrap()
}

async fn opened(stack: &Stack, who: (Uuid, Uuid), bytes: &[u8]) -> String {
    let response = open(stack, who, bytes, digest_header(bytes)).await;
    assert_eq!(response.status(), 201);
    let location = header(&response, "location");
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["offset"], 0);
    assert_eq!(body["chunk_size"], CHUNK);
    assert!(location.ends_with(body["upload_id"].as_str().unwrap()));
    location
}

fn put(
    stack: &Stack,
    who: (Uuid, Uuid),
    path: &str,
    offset: u64,
    body: &[u8],
) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .put(stack.url(&format!("{path}?offset={offset}")))
        .bearer_auth(stack.token(who.0, who.1))
        .body(body.to_vec())
}

fn chunk_of(bytes: &[u8], offset: u64) -> &[u8] {
    let start = offset as usize;
    &bytes[start..bytes.len().min(start + CHUNK as usize)]
}

async fn head(stack: &Stack, who: (Uuid, Uuid), path: &str) -> reqwest::Response {
    reqwest::Client::new()
        .head(stack.url(path))
        .bearer_auth(stack.token(who.0, who.1))
        .send()
        .await
        .unwrap()
}

async fn complete(stack: &Stack, who: (Uuid, Uuid), path: &str) -> reqwest::Response {
    reqwest::Client::new()
        .post(stack.url(&format!("{path}/complete")))
        .bearer_auth(stack.token(who.0, who.1))
        .send()
        .await
        .unwrap()
}

/// Sends every chunk of `bytes` from `offset` on, each under its digest.
async fn put_rest(stack: &Stack, who: (Uuid, Uuid), path: &str, bytes: &[u8], mut offset: u64) {
    while offset < bytes.len() as u64 {
        let chunk = chunk_of(bytes, offset);
        let sent = put(stack, who, path, offset, chunk)
            .header("content-digest", digest_header(chunk))
            .send()
            .await
            .unwrap();
        assert_eq!(sent.status(), 204);
        offset = header(&sent, "upload-offset").parse().unwrap();
    }
}

async fn offset_of(stack: &Stack, who: (Uuid, Uuid), path: &str) -> u64 {
    let response = head(stack, who, path).await;
    assert_eq!(response.status(), 204);
    header(&response, "upload-offset").parse().unwrap()
}

async fn stored_files(stack: &Stack, user: Uuid) -> u64 {
    let store = stack.messaging.attachment_store();
    store.storage_used(UserId(user)).await.unwrap()
}

#[tokio::test]
async fn resumable_a_file_goes_up_in_chunks_and_completes_with_its_digest() {
    let stack = small_chunks(|_| {}).await;
    let who = person(&stack).await;
    let bytes = pdf(2);
    let path = opened(&stack, who, &bytes).await;
    assert_eq!(
        header(&head(&stack, who, &path).await, "upload-length"),
        bytes.len().to_string()
    );

    put_rest(&stack, who, &path, &bytes, 0).await;
    assert_eq!(offset_of(&stack, who, &path).await, bytes.len() as u64);
    let done = complete(&stack, who, &path).await;

    assert_eq!(done.status(), 201);
    let body: serde_json::Value = done.json().await.unwrap();
    let id: Uuid = body["attachment_id"].as_str().unwrap().parse().unwrap();
    let stored = stack
        .messaging
        .attachment_store()
        .get(AttachmentId(id))
        .await;
    assert_eq!(
        stored.unwrap().unwrap().sha256,
        sha2::Sha256::digest(&bytes).to_vec()
    );
    assert_eq!(head(&stack, who, &path).await.status(), 404);
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_wrong_chunk_digest_is_400_and_the_offset_stays() {
    let stack = small_chunks(|_| {}).await;
    let who = person(&stack).await;
    let bytes = pdf(2);
    let path = opened(&stack, who, &bytes).await;
    put_rest(&stack, who, &path, &bytes[..CHUNK as usize], 0).await;

    let wrong = put(&stack, who, &path, CHUNK, chunk_of(&bytes, CHUNK))
        .header("content-digest", digest_header(b"other"))
        .send()
        .await
        .unwrap();

    let (status, code, _) = refusal_of(wrong).await;
    assert_eq!((status, code.as_str()), (400, "digest_mismatch"));
    assert_eq!(offset_of(&stack, who, &path).await, CHUNK);
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_chunk_out_of_order_is_409_with_the_current_offset() {
    let stack = small_chunks(|_| {}).await;
    let who = person(&stack).await;
    let bytes = pdf(2);
    let path = opened(&stack, who, &bytes).await;
    put_rest(&stack, who, &path, &bytes[..CHUNK as usize], 0).await;

    let ahead = put(&stack, who, &path, 2 * CHUNK, chunk_of(&bytes, 2 * CHUNK))
        .send()
        .await
        .unwrap();

    assert_eq!(header(&ahead, "upload-offset"), CHUNK.to_string());
    let (status, code, body) = refusal_of(ahead).await;
    assert_eq!((status, code.as_str()), (409, "offset_mismatch"));
    assert_eq!(body["offset"], CHUNK);
    assert_eq!(offset_of(&stack, who, &path).await, CHUNK);
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_dropped_connection_resumes_and_completes_whole() {
    let stack = small_chunks(|_| {}).await;
    let who = person(&stack).await;
    let bytes = pdf(2);
    let path = opened(&stack, who, &bytes).await;
    put_rest(&stack, who, &path, &bytes[..CHUNK as usize], 0).await;
    let token = stack.token(who.0, who.1);
    let head = format!(
        "PUT {path}?offset={CHUNK} HTTP/1.1\r\nhost: push.test\r\nauthorization: Bearer {token}\r\n\
         content-length: {CHUNK}\r\n\r\n"
    );
    let mut stream = TcpStream::connect(stack.gateway).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    stream
        .write_all(&chunk_of(&bytes, CHUNK)[..5])
        .await
        .unwrap();
    drop(stream);
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(offset_of(&stack, who, &path).await, CHUNK);
    put_rest(&stack, who, &path, &bytes, CHUNK).await;
    let done = complete(&stack, who, &path).await;

    assert_eq!(done.status(), 201);
    let body: serde_json::Value = done.json().await.unwrap();
    let id: Uuid = body["attachment_id"].as_str().unwrap().parse().unwrap();
    let stored = stack
        .messaging
        .attachment_store()
        .get(AttachmentId(id))
        .await;
    assert_eq!(
        stored.unwrap().unwrap().sha256,
        sha2::Sha256::digest(&bytes).to_vec()
    );
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_whole_file_digest_mismatch_stores_nothing() {
    let stack = small_chunks(|_| {}).await;
    let who = person(&stack).await;
    let bytes = pdf(2);
    let response = open(&stack, who, &bytes, digest_header(b"another file")).await;
    let path = header(&response, "location");
    put_rest(&stack, who, &path, &bytes, 0).await;

    let done = complete(&stack, who, &path).await;

    let (status, code, _) = refusal_of(done).await;
    assert_eq!((status, code.as_str()), (400, "digest_mismatch"));
    assert_eq!(stored_files(&stack, who.0).await, 0);
    assert_eq!(head(&stack, who, &path).await.status(), 404);
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_session_belongs_to_its_user_and_can_be_aborted() {
    let stack = small_chunks(|_| {}).await;
    let (owner, stranger) = (person(&stack).await, person(&stack).await);
    let bytes = pdf(2);
    let path = opened(&stack, owner, &bytes).await;

    assert_eq!(head(&stack, stranger, &path).await.status(), 404);
    let put = put(&stack, stranger, &path, 0, chunk_of(&bytes, 0));
    assert_eq!(put.send().await.unwrap().status(), 404);
    assert_eq!(complete(&stack, stranger, &path).await.status(), 404);
    let delete = |who: (Uuid, Uuid)| {
        reqwest::Client::new()
            .delete(stack.url(&path))
            .bearer_auth(stack.token(who.0, who.1))
            .send()
    };
    assert_eq!(delete(stranger).await.unwrap().status(), 404);
    assert_eq!(offset_of(&stack, owner, &path).await, 0);

    assert_eq!(delete(owner).await.unwrap().status(), 204);
    assert_eq!(head(&stack, owner, &path).await.status(), 404);
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_session_needs_its_headers_and_a_token() {
    let stack = small_chunks(|_| {}).await;
    let who = person(&stack).await;
    let bytes = pdf(2);
    let client = reqwest::Client::new();

    let nameless = reqwest::Client::new()
        .post(stack.url("/v1/attachments/uploads"))
        .bearer_auth(stack.token(who.0, who.1))
        .header("content-disposition", "attachment; filename=\"a.pdf\"")
        .header("upload-length", bytes.len())
        .send()
        .await
        .unwrap();
    assert_eq!(refusal_of(nameless).await.1, "digest_required");
    let unsized_ = reqwest::Client::new()
        .post(stack.url("/v1/attachments/uploads"))
        .bearer_auth(stack.token(who.0, who.1))
        .header("content-digest", digest_header(&bytes))
        .send()
        .await
        .unwrap();
    assert_eq!(refusal_of(unsized_).await.1, "bad_request");
    let anonymous = client
        .post(stack.url("/v1/attachments/uploads"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    let path = opened(&stack, who, &bytes).await;
    let bare = client
        .put(stack.url(&format!("{path}?offset=0")))
        .body(chunk_of(&bytes, 0).to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(bare.status(), 401);
    let short = put(&stack, who, &path, 0, &bytes[..3])
        .send()
        .await
        .unwrap();
    assert_eq!(refusal_of(short).await.1, "bad_chunk_length");
    stack.stop().await;
}

#[tokio::test]
async fn resumable_open_sessions_count_against_the_storage_and_the_session_limit() {
    let stack = small_chunks(|settings| {
        settings.files.storage.bytes_per_user = 100;
        settings.files.sessions.max_open = 2;
    })
    .await;
    let who = person(&stack).await;
    let bytes = pdf(1);
    let first = opened(&stack, who, &bytes).await;

    let full = open(&stack, who, &pdf(3), digest_header(&pdf(3))).await;
    let (status, code, body) = refusal_of(full).await;
    assert_eq!((status, code.as_str()), (413, "quota_exceeded"));
    assert_eq!(body["remaining"], 100 - bytes.len());
    opened(&stack, who, &bytes).await;
    let third = open(&stack, who, &bytes, digest_header(&bytes)).await;
    assert_eq!(third.status(), 429);

    let delete = reqwest::Client::new()
        .delete(stack.url(&first))
        .bearer_auth(stack.token(who.0, who.1))
        .send()
        .await
        .unwrap();
    assert_eq!(delete.status(), 204);
    assert_eq!(
        open(&stack, who, &bytes, digest_header(&bytes))
            .await
            .status(),
        201
    );
    stack.stop().await;
}

#[tokio::test]
async fn resumable_an_incomplete_file_is_409_and_an_expired_session_is_410() {
    let stack = small_chunks(|settings| settings.files.sessions.ttl = Duration::from_secs(1)).await;
    let who = person(&stack).await;
    let bytes = pdf(2);
    let path = opened(&stack, who, &bytes).await;
    put_rest(&stack, who, &path, &bytes[..CHUNK as usize], 0).await;

    let early = complete(&stack, who, &path).await;
    assert_eq!(refusal_of(early).await.1, "incomplete");
    tokio::time::sleep(Duration::from_millis(1300)).await;

    let late = put(&stack, who, &path, CHUNK, chunk_of(&bytes, CHUNK))
        .send()
        .await;
    let (status, code, _) = refusal_of(late.unwrap()).await;
    assert_eq!((status, code.as_str()), (410, "session_expired"));
    assert_eq!(head(&stack, who, &path).await.status(), 410);
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_path_that_is_not_a_session_is_404() {
    let stack = small_chunks(|_| {}).await;
    let who = person(&stack).await;

    let unknown = head(&stack, who, "/v1/attachments/uploads/not-a-session").await;

    assert_eq!(unknown.status(), 404);
    stack.stop().await;
}

#[tokio::test]
async fn resumable_a_chunk_needs_its_digest_unless_the_setting_is_off() {
    let strict = small_chunks(|_| {}).await;
    let who = person(&strict).await;
    let bytes = pdf(2);
    let path = opened(&strict, who, &bytes).await;

    let bare = put(&strict, who, &path, 0, chunk_of(&bytes, 0))
        .send()
        .await;

    let (status, code, _) = refusal_of(bare.unwrap()).await;
    assert_eq!((status, code.as_str()), (400, "digest_required"));
    assert_eq!(offset_of(&strict, who, &path).await, 0);
    strict.stop().await;

    let lax = small_chunks(|settings| settings.files.require_upload_digest = false).await;
    let who = person(&lax).await;
    let path = opened(&lax, who, &bytes).await;
    let taken = put(&lax, who, &path, 0, chunk_of(&bytes, 0)).send().await;
    assert_eq!(taken.unwrap().status(), 204);
    lax.stop().await;
}
