# Attachments: images and files

Messages can carry up to four images and up to ten files. A client uploads each one over
HTTPS, then sends a text message (the caption, which may be empty) that references the
uploads. Every recipient gets the metadata of each with the message. An image also has a
small inline thumbnail. The full image or file loads on demand, with the access token or
through a short-lived signed link. Design:
[spec 2026-12-09](superpowers/specs/2026-12-09-image-attachments-design.md). Where this
guide and the spec differ, this guide describes what the code does.

- [1. Status](#1-status)
- [2. Flow](#2-flow)
- [3. HTTP API](#3-http-api)
- [4. Protocol](#4-protocol)
- [5. Validation and processing](#5-validation-and-processing)
- [6. Quotas and limits](#6-quotas-and-limits)
- [7. Storage and lifecycle](#7-storage-and-lifecycle)
- [8. Configuration](#8-configuration)
- [9. Client recipes](#9-client-recipes)
- [10. Migration, rotation and recovery](#10-migration-rotation-and-recovery)
- [11. Storage validation](#11-storage-validation)

## 1. Status

| Part | Status |
|---|---|
| Protocol (`Send.attachments`, `Deliver.attachments`, `CAPABILITY_ATTACHMENTS`, `AttachmentLink`), the gateway's HTTP routes, message-svc's validation, storage, quotas and garbage collection | available in this release, **off by default** in both services ([§8](#8-configuration)) |
| push-sdk, the C and Node bindings | SDK support: see [docs/sdk-bindings.md](sdk-bindings.md). Opt in with `attachments: true` in the client config (Rust: `Config::attachments`) once your UI renders attachments; without it you receive the `[image]` text fallback |
| The agent bridge | the owner's images reach the backend (Coda as images), and the backend sends images with `send_image`: [docs/agent-bridge.md §25](agent-bridge.md#25-images) |
| The Helm chart | available, **on by default** (`attachments.enabled: true`, `attachments.files.enabled: true`): the `attachments.*` values, the `attachment-link-key` secret (message-svc only), the `/v1/attachments` Ingress and the smoke test's images and files scenarios; see [docs/deployment-configuration.md](deployment-configuration.md#image-attachments) |

Images are PNG, JPEG, WebP and GIF. They are re-encoded, and each has a thumbnail. Files
are everything else a policy allows. They are stored as sent.

### 1.1 Files at a glance

- **Files.** A request with a `Content-Disposition` header uploads a file
  ([§3.1](#31-post-v1attachments)). The type comes from the bytes, never from the name. A
  policy decides which types are accepted, and executables, scripts and installers are
  always refused ([§8.3](#83-file-settings-message-svc-only)). The policy decides on the type
  after the name refined it: plain text named `run.bat` is a script. The name is cleaned of paths
  and control characters. The default size limit is 25 MiB.
- **Digests.** A file upload carries its SHA-256 in `Content-Digest` (RFC 9530). The server
  refuses bytes that do not match. A download carries `Content-Digest` and `Repr-Digest`,
  and the message carries the SHA-256 too, so a client can prove it got the bytes that were
  sent ([§3.2](#32-get-v1attachmentsid)).
- **Resumable uploads.** A session takes a big file in chunks, in order, and goes on after a
  break ([§3.1, Resumable uploads](#resumable-uploads)).
- **Scanning.** A scan hook you run can hold each file until it answers clean
  ([§8.4](#84-content-scans-message-svc-only)).
- **Browser.** A page uploads and downloads files with `fetch` and `crypto.subtle`
  ([§9.2](#92-browser-files)).

## 2. Flow

1. **Upload.** The client posts the image bytes to `POST /v1/attachments` with its access
   token ([§3.1](#31-post-v1attachments)). message-svc checks the type from the bytes,
   checks the dimensions, strips metadata, applies the EXIF orientation, makes a
   thumbnail and stores the result ([§5](#5-validation-and-processing)). The answer is an
   `attachment_id`, valid for 24 hours. The upload belongs to the uploader and to no
   message yet.
2. **Send.** The client sends a `Send` frame of `CONTENT_TYPE_TEXT` whose `attachments`
   list the upload ids ([§4.2](#42-send)). The send claims the uploads in its transaction:
   from then on they belong to the message and cannot be used again.
3. **Thumbnail.** Every `Deliver` of the message (live and in history) carries its
   `Attachment`s: type, size, dimensions, SHA-256 and the thumbnail bytes
   ([§4.3](#43-deliver-history-edits-and-deletes)). A client draws the thumbnails with no
   further request.
4. **Download.** To get the full image, the client fetches `/v1/attachments/<id>` with its
   access token ([§3.2](#32-get-v1attachmentsid)).
5. **Link.** An `<img src>` cannot send a token. For that, the client asks for a link with an
   `AttachmentLink` request ([§4.4](#44-attachmentlink)). The answer is a relative URL, signed
   for this user and valid for 5 minutes by default. After that, the client asks for a new one.

## 3. HTTP API

Both routes are served by the gateway on the same listener and origin as `/v1/socket`
(`https://<host>/v1/attachments…` for `wss://<host>/v1/socket`), and only when the gateway
has `PUSH_ATTACHMENTS_ENABLED=true`. The gateway sends no CORS headers: a browser page
that calls them must be served from the gateway's origin (or behind the same reverse
proxy).

Upload and download error answers are JSON with `Content-Type: application/json`,
`Cache-Control: no-store` and `X-Content-Type-Options: nosniff`:

```json
{"error": "<code>", "message": "<human-readable text>", "retryable": false}
```

The flat `error` string and `message` fields are unchanged for older clients.
`retryable` is additive: it is `true` for `timeout` (408), `rate_limited` (429),
`unavailable` and `device_not_ready` (503), and `false` for all other errors,
including `not_available` (503, attachments disabled). A retryable error means the
same operation may succeed later; respect `Retry-After` when present. Token errors
require refreshing or signing in before retrying; malformed input and invalid images
require correction. An expired download link requires a new link rather than retrying
the old URL.

At most `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` (default 64) attachment requests, uploads
and downloads together, are served by one gateway at once; each holds its place until its
response body has been sent. One more is answered `503` `unavailable` with
`Retry-After: 1`. Tokens, signatures and image bytes are never logged.

### 3.1 `POST /v1/attachments`

Request:

| Part | Value |
|---|---|
| `Authorization` | `Bearer <access token>`, the same token the WebSocket's `Identify` takes, checked the same way: the gateway verifies the token, then message-svc checks its device as for `Identify` |
| `Content-Length` | optional (a chunked body is fine); a value above the gateway's `PUSH_ATTACHMENT_MAX_BYTES` (default 10 MiB) is refused with `413` before any byte is read |
| `Content-Type` | optional and ignored: the type is recognised from the bytes ([§5](#5-validation-and-processing)) |
| Body | the raw image bytes (not multipart, not base64) |

The gateway streams the body to message-svc in 64 KiB chunks and counts the bytes as they
pass: past the limit it stops reading and answers `413`, and message-svc stores nothing.
A body must bring 240 KiB in every 30 seconds ([settings](deployment-configuration.md#image-attachments)). One that
stops or is far slower ends with `408`. So does one whose first byte does not come within 10 seconds. A whole body may
take 5 minutes, and a large one as long as the least speed needs, 55 minutes at most.

Success is `201 Created`, with `Cache-Control: no-store`:

```json
{"attachment_id": "0f9b3c7e-6a51-4c8e-9d2a-3b1f5e8c7d64", "expires_at": 1765400000000000}
```

`attachment_id` is a UUID (put its 16 bytes in `AttachmentRef.attachment_id`).
`expires_at` is when the unclaimed upload expires, in microseconds since the Unix epoch
by the server's clock: 24 hours after the upload. Send the message before then.

Errors:

| Status | `error` | When |
|---|---|---|
| `400` | `bad_request` | `Content-Length` is not a number, or the body broke off |
| `401` | `unauthenticated` | no `Authorization: Bearer` token |
| `401` | `invalid_token`, `token_expired` | the token does not verify, or has expired: refresh it and retry |
| `401` | another `ERROR_CODE_*` name in snake case, such as `password_changed` | message-svc refused the device's sign-in (as `Identify` would) |
| `403` | an `ERROR_CODE_*` name in snake case, such as `unknown_device` | message-svc refused the device (as `Identify` would) |
| `408` | `timeout` | the body stopped or came too slowly, or the upload took longer than its deadline |
| `413` | `too_large` | the body (or its `Content-Length`) is over `PUSH_ATTACHMENT_MAX_BYTES` |
| `415` | `unsupported_type` | the bytes are not a PNG, JPEG, WebP or GIF image |
| `422` | `too_many_pixels` | the image is over the pixel or side limit ([§5](#5-validation-and-processing)) |
| `422` | `too_many_frames` | an animation has too many frames, or too many pixels over all of them |
| `422` | `undecodable` | the image is damaged or cannot be decoded |
| `422` | `invalid` | any other refusal of the request (the message says why) |
| `429` | `rate_limited` | a quota is exhausted, or the user already has 2 uploads in progress ([§6](#6-quotas-and-limits)); `Retry-After` gives the seconds to wait |
| `503` | `unavailable` | too many attachment requests at once, the token keys cannot be checked now, or message-svc is unreachable; `Retry-After: 1` |
| `503` | `device_not_ready` | the device was just registered and is not ready yet; `Retry-After: 1` |
| `503` | `not_available` | message-svc does not have attachments enabled |

A `404` means the gateway does not serve attachments at all (its
`PUSH_ATTACHMENTS_ENABLED` is off).

#### Files

A request with a `Content-Disposition` header uploads a file, not an image. The body is stored
byte for byte, up to `PUSH_ATTACHMENT_MAX_FILE_BYTES`. Files need `PUSH_ATTACHMENT_FILES_ENABLED`
on message-svc ([§8.3](#83-file-settings-message-svc-only)). The gateway passes on at most 250
MiB of a file. message-svc refuses what is over the file limit with `413` `too_large`.

A file that sends its `Content-Length` streams. The gateway sends 64 KiB chunks and message-svc
writes them to the byte store as they come. It hashes the bytes and keeps the first 64 KiB to
detect the type, and nothing else is held. A refusal after the last byte deletes the object, so
a refused file leaves nothing. A file without a length is buffered, and at most 100 MiB of it
is taken. Images are always buffered.

| Header | Value |
|---|---|
| `Content-Disposition` | `attachment; filename*=UTF-8'<percent-encoded name>` (RFC 8187), or `filename="<name>"`. The name is shown to people, never used to pick the type. The server cleans it: no path, control or bidirectional characters |
| `Content-Digest` | `sha-256=:<base64>:` (RFC 9530), the SHA-256 of the exact bytes. Required for files unless `PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST` is `false`. An image upload may send it too, and it is then checked |

The server hashes the body while it receives it. It stores a file only when four things hold.
The hash matches the digest. The detected type passes the policy. The hash is not on the
blocklist. The file fits the user's storage. A refusal stores nothing. The stored type is the detected type: a
`.pdf` that holds an executable is refused as an executable. The `sha256` of a file in `Deliver`
is the digest the client sent.

| Status | `error` | When |
|---|---|---|
| `400` | `digest_mismatch` | the body is not what `Content-Digest` says |
| `400` | `digest_required` | a file came without `Content-Digest` and the server requires it |
| `400` | `bad_request` | `Content-Digest` is not `sha-256=:<base64 of 32 bytes>:` |
| `413` | `quota_exceeded` | the file does not fit the storage quota. The JSON has `remaining`, the bytes that still fit |
| `415` | `type_not_allowed` | the detected type is refused by the policy, or it is an executable, script or installer |
| `422` | `blocked_content` | the SHA-256 is on the hash blocklist |
| `429` | `rate_limited` | the file bytes of the last 24 hours are used up (`Retry-After` is an upper bound), or another quota ([§6](#6-quotas-and-limits)) |
| `503` | `not_available` | the server does not accept files |

#### Resumable uploads

A big file or a bad network needs an upload that can go on after a break. A session takes a
file in chunks of one size, in order. A chunk is stored on its own, so a dropped request loses
only that chunk. Any message-svc replica can take any chunk. A session belongs to the user who
opened it. Any other user gets `404`. Use it for files above 8 MiB. Smaller files fit one
`POST /v1/attachments`.

| Request | What it does |
|---|---|
| `POST /v1/attachments/uploads` | Opens a session. Send `Upload-Length` (the size of the file), `Content-Digest` (the SHA-256 of the whole file) and `Content-Disposition` (the name). A session always needs the digest, whatever `PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST` says. Answers `201` with `{"upload_id", "offset", "chunk_size", "expires_at"}` and a `Location` |
| `PUT /v1/attachments/uploads/{id}?offset=N` | Takes the chunk that starts at byte `N`. `Content-Length` is required. Every chunk but the last is exactly `chunk_size` bytes. `Content-Digest` is required unless `PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST` is `false`, and is checked. Answers `204` with the new `Upload-Offset` |
| `HEAD /v1/attachments/uploads/{id}` | Answers `204` with `Upload-Offset`, the bytes stored, and `Upload-Length`. Ask it after a break |
| `POST /v1/attachments/uploads/{id}/complete` | Checks and stores the file, then answers `201` as `POST /v1/attachments` does |
| `DELETE /v1/attachments/uploads/{id}` | Deletes the session and its chunks. Answers `204` |

Opening a session counts as one upload of the hour. The bytes of each chunk count toward the day when they arrive, also
when the session is given up later. A chunk over the bytes of the day is refused before it is read. Use a session on
a bad network: when a chunk breaks off and arrives on a later try, only the whole chunk counts. That holds for 4 tries
of its size ([`PUSH_ATTACHMENT_UPLOAD_CHUNK_RETRIES`](#83-file-settings-message-svc-only)), and bytes over that count.

To complete a session and to delete it count as changes, and to ask for its offset counts as a read. Both have a
[limit per minute](deployment-configuration.md#limits-of-the-gateway), with `429` over it. After a `429` wait for
`Retry-After` before you ask for the offset again.

To resume, send `HEAD`, then send the chunk that starts at `Upload-Offset`. A chunk that is not
the next one stores nothing and is answered `409` with the current offset in `offset` and in
`Upload-Offset`. A chunk that breaks off stores nothing either.

`complete` runs the checks of a streamed upload on the bytes of all chunks in order. The chunks
are never held whole: they stream into the final object. The SHA-256 of the whole file must
match the digest of the session. The detected type must pass the policy. The hash must not be
on the blocklist. The file must fit the storage quota. A file that is refused closes the
session and deletes its chunks, so nothing is stored. This holds for a refusal of the type, the
hash, the digest and the quota. A failure of the byte store leaves the
session open, and `complete` can be sent again.

An open session counts its whole declared size against the storage quota of its user until it
is completed, aborted or expired. A session that does not fit is refused at the start with
`413` `quota_exceeded`. A session expires `PUSH_ATTACHMENT_UPLOAD_SESSION_TTL_SECONDS` after it
opened. The garbage collection removes expired sessions every ten minutes, and the drain
deletes their chunk objects.

| Status | `error` | When |
|---|---|---|
| `400` | `digest_mismatch` | a chunk does not match its `Content-Digest`, or the file does not match the digest of the session |
| `400` | `digest_required` | the session came without `Content-Digest`, or a chunk did without it while the server requires it |
| `400` | `bad_chunk_length` | the chunk is not the size expected at its offset |
| `400` | `bad_request` | `Upload-Length`, `offset` or `Content-Length` is missing or not a number |
| `404` | `not_found` | no such session, or it is another user's |
| `409` | `offset_mismatch` | the chunk is not the next one; the JSON has `offset` |
| `409` | `incomplete` | `complete` came before every byte was stored |
| `410` | `session_expired` | the session has expired |
| `413` | `quota_exceeded` | the file does not fit the storage quota, or is over the largest file (`too_large`) |
| `429` | `rate_limited` | the user holds the most open sessions, opened too many in an hour, or used up the file bytes of the day |

The other refusals of [`POST /v1/attachments`](#31-post-v1attachments) apply at `complete`.

### 3.2 `GET /v1/attachments/{id}`

There are three ways to ask. All check the same rights and give the same bytes.

| | `token` | `header` | `query` |
|---|---|---|---|
| Request | `/v1/attachments/<uuid>` with `Authorization: Bearer <access token>` | `AttachmentLinkReply.url_without_signature`, with `X-Attachment-Signature: <signature>` | `AttachmentLinkReply.url` alone |
| Use it for | code that fetches the bytes, such as an app that checks digests | code that holds a link and no token, such as a shared viewer or a service | what the browser loads by itself, such as `<img src>` |
| In the URL | no credential | no credential | a credential that works until the link expires |

**Use the access token where you can.** A proxy, a CDN or a firewall in front of the gateway often
logs whole URLs. Who reads such a log can fetch the file of a `query` link until it expires.

A request in two forms at once is refused with `400`, so it is always clear which one counts.

A deployment can switch each form off with `PUSH_ATTACHMENT_DOWNLOAD_METHODS`
([§8.2](#82-image-processing-and-signed-link-settings)). A request in a form that is off is refused
with `403` `download_method_off`, also with a link from before the change. Both the gateway and
message-svc check this ([§8.2](#82-image-processing-and-signed-link-settings) says what holds while
they differ).

#### With an access token

The token is the one that uploads and `Identify` take, and the device is checked in the same way. The
user gets an attachment in two cases:

- They can still see a message that holds it.
- They own an agent that can still see such a message. A link of the owner view
  ([§3.3](#33-agent-owner-message-attachments)) is not needed.

A server that is older than this answers `403` `forbidden`. Then ask for a link, as for
`download_method_off`. The SDK does this by itself.

#### With a signed link

The link from `AttachmentLinkReply.url` ([§4.4](#44-attachmentlink)) is a relative
reference:

```
/v1/attachments/<uuid>?exp=<µs>&u=<user uuid>&sig=<base64url>
```

Resolve it against the gateway's HTTP origin (the host serving `/v1/socket`, with `https`
for `wss`), for example `new URL(url, "https://chat.example.com")`. Use it as it is: do not
rebuild or reorder the query. `exp` is the expiry in microseconds, `u` the user the link
was issued to and `sig` the HMAC-SHA256 signature over the attachment id, `exp` and `u`
(base64url without padding). The signature alone authorizes the request. Anyone who holds the
URL can fetch the image until it expires, so do not log or share links. Owner-view links
([§3.3](#33-agent-owner-message-attachments)) use an opaque
`sig=owner.<owner UUID>.<MAC>` and `u=<agent UUID>` instead: the signature binds both
identities and downloads re-check current ownership and the agent's message visibility.
Do not parse or construct either form of signature in clients.

To keep the signature out of the URL, take `url_without_signature` and `signature` from the same
answer. Send the signature in the header `X-Attachment-Signature`. It is the same value with the same
check, for owner-view links too. The header is as secret as an access token, and the server never logs
it.

#### The answer

Success is `200 OK`, the bytes streamed with these headers:

| Header | Image | File |
|---|---|---|
| `Content-Type` | the stored type (`image/png`, `image/jpeg`, `image/webp` or `image/gif`) | the stored type |
| `Content-Length` | the stored size, equal to `Attachment.size` | the same |
| `Content-Disposition` | `inline` | `attachment; filename="<ASCII name>"; filename*=UTF-8''<RFC 8187 name>` |
| `X-Content-Type-Options` | `nosniff` | `nosniff` |
| `Content-Security-Policy` | `default-src 'none'; img-src 'self'` | `sandbox; default-src 'none'` |
| `Cache-Control` | `private, max-age=<seconds left of the link>` | `private, no-store` |
| `Content-Digest`, `Repr-Digest` | `sha-256=:<base64>:` | the same |
| `Accept-Ranges` | none | `bytes` |
| `Cross-Origin-Resource-Policy` | `same-site` | `same-site` |

A download with an access token has the same headers, except these two: `Cache-Control` is
`private, no-store` for images too, and `Vary` is `Authorization`. With the signature in a header,
`Vary` is `x-attachment-signature`.

The bytes hash to `Attachment.sha256`. A file downloads under its cleaned name, ending in the
extension that fits its stored type: `invoice.pdf.hta` stored as text downloads as
`invoice.pdf.hta.txt`. The SDK saves a file under the same name. The server checks the SHA-256 while it streams. If the stored bytes do not
match, it holds back the last part and ends the response with an error, so the client sees a
broken transfer. It counts the failure in `push_attachment_integrity_failures_total`. An image
stored without a digest is not checked.

A file also answers one `Range: bytes=<first>-<last>`, `bytes=<first>-` or `bytes=-<length>`.
The answer is `206 Partial Content` with `Content-Range`, and `Content-Length` is the part. It
has `Repr-Digest` of the whole file and no `Content-Digest`, because the part is not hashed.
The server cannot check the SHA-256 of a part. The encryption of the store still authenticates
each segment it reads. A range that starts past the end is `416` with `Content-Range: bytes */<size>`.
A range that covers the whole file is answered `200` and checked like any download. The server
ignores a `Range` it cannot read, several ranges, `If-Range`, and any `Range` on an image. A
`HEAD` with a range gets the headers of the `206`. Each ranged `GET` records `attachment.accessed`.

The body must be sent within what is left of the
link's lifetime (with a token, the lifetime of a new link), at least 60 seconds and at most 10 minutes; a body still streaming then
is cut off (the response ends with an error rather than short).

Errors:

| Status | `error` | When |
|---|---|---|
| `400` | `bad_request` | two forms at once: an access token with a part of a link, or the signature in the URL and in the header |
| `401` | `unauthenticated` | neither an access token nor a link came |
| `401` | `invalid_token`, `token_expired` | the access token does not verify, or has expired: refresh it and retry |
| `401` | another `ERROR_CODE_*` name in snake case, such as `password_changed` | the sign-in of the token's device was refused (as `Identify` would) |
| `403` | `download_method_off` | the server does not take downloads in this form |
| `403` | `unknown_device` | the token's device was refused (as `Identify` would) |
| `403` | `forbidden` | the signature is wrong, the link has expired, or a query parameter is missing or malformed: ask for a new link |
| `403` | `blocked_content` | the SHA-256 is on the hash blocklist, or a scan quarantined the file. A hash added after the upload blocks the download |
| `409` | `scan_pending` | the file waits for its scan. Try again shortly; the entry is delivered again when the verdict comes ([§8.4](#84-content-scans-message-svc-only)) |
| `404` | `not_found` | the path is not a UUID, the attachment does not exist or was deleted, its message was deleted, or the user can no longer see the message. With a token, the same answer for every attachment that is not the user's to see |
| `429` | `rate_limited` | the user already has 4 downloads streaming from this gateway; `Retry-After: 1` |
| `503` | `unavailable` | too many attachment requests at once, the token keys cannot be checked now, or message-svc is unreachable; `Retry-After: 1` |
| `503` | `device_not_ready` | the token's device was just registered and is not ready yet; `Retry-After: 1` |

### 3.3 Agent-owner message attachments

The authenticated agent-owner messages endpoint,
`GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages`, retains its
fallback body (`[image]` / `[n images]` plus the masked caption) and image count.
Its additive `attachment_metadata` array exposes each image's `attachment_id`,
`media_type`, `size`, `width`, `height`, `thumbnail` and `sha256`.
`attachment_id` is a UUID string; `thumbnail` and `sha256` use standard padded base64.
The existing numeric `attachments` field is unchanged.
Deleted entries have an empty `attachment_metadata` array.

To open one image, the owner fetches `/v1/attachments/<attachment_id>` with their own access token
([§3.2](#32-get-v1attachmentsid)). For an `<img src>`, the owner asks for a link:

```
GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link
Authorization: Bearer <owner access token>
```

auth-svc logs each such request as `agent.view.attachment_link`. A download with the owner's token has
no such line, because it asks auth-svc for nothing. With the audit trail on, both forms record
`attachment.accessed` with the owner as the reader.

Like the other agent-management routes, this is served by auth-svc; the resulting
download URL is served by the gateway.
Success is `200` with `url`, `url_without_signature`, `signature` and `expires_at`, as in
`AttachmentLinkReply`. The parts of a form that is off are left out. Resolve `url` and download as in [§3.2](#32-get-v1attachmentsid);
the link is a bearer secret with the same short lifetime.
The route binds the caller to the agent's owner and checks the conversation, message
and attachment together. A non-owner, another agent's owner, a mismatched path, or a
deleted/inaccessible message or attachment receives `404`, without revealing which
part failed. Owner visibility does not make the owner a conversation member or grant
the owner's ordinary `AttachmentLink` request access to the agent's messages.
Issuance and download both require a live owner and agent and the agent's continued
visibility of the message. Deleting either principal revokes the link even when another
participant uploaded the image and its bytes still exist.
This owner-management route uses the usual REST error envelope
`{"error":{"code":"…","message":"…","retryable":false}}`, not the legacy flat
upload/download envelope.

## 4. Protocol

All in [`frame.proto`](../crates/push-proto/proto/push/v1/frame.proto) (`push.v1`). The
release uses field 18 of `Send` and `Deliver`, reserved for attachments until now; every
other field number is unchanged.

```proto
message Ready {
  // Existing fields 1–4 are unchanged.
  uint64 attachment_max_bytes = 5; // configured limit; zero if not offered/unknown
}

message AttachmentRef {            // on Send.attachments = 18
  bytes attachment_id = 1;         // 16 bytes, from POST /v1/attachments
}

message Attachment {               // on Deliver.attachments = 18
  bytes attachment_id = 1;         // 16 bytes
  string media_type = 2;           // "image/png", "image/jpeg", "image/webp" or "image/gif"
  uint64 size = 3;                 // bytes of the stored image (metadata stripped)
  uint32 width = 4;                // pixels, orientation applied
  uint32 height = 5;
  bytes thumbnail = 6;             // image/webp or image/jpeg, longest side ≤ 160 px, ≤ 8 KiB
  bytes sha256 = 7;                // SHA-256 of the stored image, 32 bytes
}

message AttachmentLink {           // Request.attachment_link = 26
  bytes message_id = 1;
  bytes attachment_id = 2;
}

message AttachmentLinkReply {      // Response.attachment_link = 15
  string url = 1;                  // relative: /v1/attachments/<uuid>?exp&u&sig
  int64 expires_at = 2;            // µs, server clock
  string url_without_signature = 3; // relative: /v1/attachments/<uuid>?exp&u
  string signature = 4;            // for X-Attachment-Signature
}

enum Capability {
  CAPABILITY_CALLS = 1;
  CAPABILITY_ATTACHMENTS = 2;
}
```

### 4.1 Capability and fallback

- message-svc lists `CAPABILITY_ATTACHMENTS` (to the gateway) when its
  `PUSH_ATTACHMENTS_ENABLED` is on.
- The gateway lists it in `Ready.capabilities` when its own `PUSH_ATTACHMENTS_ENABLED` is
  on (the HTTP routes are mounted) and message-svc offers it. Without it in `Ready`, hide
  the attach button.
- `Ready.attachment_max_bytes` is an additive `uint64`: when `Ready.capabilities`
  offers `CAPABILITY_ATTACHMENTS`, it reports the gateway's configured
  `PUSH_ATTACHMENT_MAX_BYTES`, not a hardcoded default. Without that capability it is
  zero. Old servers also omit the field (zero); clients must treat zero as unknown,
  not as a zero-byte upload limit. Keep the gateway and message-svc limits aligned
  ([§8](#8-configuration)).
  Rust reads it with `Client::attachment_max_bytes() -> Option<u64>`; Node uses
  `attachmentMaxBytes()` and C `push_client_attachment_max_bytes`
  ([binding semantics](sdk-bindings.md#image-attachments)).
- A client lists it in `Identify.capabilities` when it can show attachments. push-sdk and
  its bindings list it only when the app opts in with `attachments: true` in the client
  config (Rust: `Config::attachments`); do so once your UI renders attachments. Without
  it you receive the `[image]` text fallback below.

A connection is attachments-active when both its `Identify` and its `Ready` list it.
Every other connection (an older client, or a server with attachments off) receives the
text fallback instead: on the live path and in history, edit entries included, the
gateway clears `Deliver.attachments` and sets the body to `[image]` (one attachment) or
`[n images]` (two to four, such as `[3 images]`), followed by `" "` and the caption when
there is one. A photo captioned `look` reads `[image] look`; an uncaptioned pair reads
`[2 images]`. Deleted entries (no body) pass through unchanged. The owner view of an
agent's chats (`GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages`) shows
bodies the same way and counts the images in each entry's numeric `attachments`, with
metadata in the additive `attachment_metadata` array ([§3.3](#33-agent-owner-message-attachments)).

A connection that lists `CAPABILITY_ATTACHMENTS` but not `CAPABILITY_FILE_ATTACHMENTS` keeps
its images as attachments. Each file becomes a `[file: name, size]` label in the body, before
the caption. A connection without attachments gets one text: the image label, then the file
labels, then the caption, such as `[image] [file: report.pdf, 2.4 MB] look`. Sizes use decimal
units. Control and invisible characters in a name are dropped.

A file that a scan quarantined reads `[file blocked: name]` in the same places, without its size. An
image that a scan quarantined is left out of the image count and reads `[image blocked]`. A file that
still waits for its scan reads as any other file.

### 4.2 Send

A `Send` with a non-empty `attachments` list follows these rules; a `Send` without
attachments keeps the existing rules.

- `content_type` must be `CONTENT_TYPE_TEXT`. Its `body` is the caption and may be empty;
  a non-empty caption is checked as any text message.
- At most 4 images and, when files are on, at most `PUSH_ATTACHMENT_FILES_MAX_PER_MESSAGE` files
  (default 10), all distinct, in display order. A message with files and no images is fine.
- Every upload must be the sender's own, unclaimed (not used by another message) and
  unexpired (uploaded less than 24 hours ago).

A refusal is an `Error` frame carrying the `client_msg_id`, and stores nothing:

| `code` | `message` |
|---|---|
| `ERROR_CODE_INVALID` | `only a text message carries attachments` |
| `ERROR_CODE_INVALID` | `a message carries at most 4 attachments` (more than the images and files together), `a message carries at most 4 images`, or `a message carries at most N files` |
| `ERROR_CODE_INVALID` | `an attachment is referenced twice` |
| `ERROR_CODE_ATTACHMENT_EXPIRED` (35) | `invalid input: expired` or `invalid input: unknown attachment` (expired, missing or already collected upload); existing diagnostic text is retained |
| `ERROR_CODE_INVALID` | `invalid input: not your upload`, `invalid input: already used` |
| `ERROR_CODE_INVALID` | an `attachment_id` that is not 16 bytes |
| `ERROR_CODE_NOT_AVAILABLE` | `attachments are not available on this server` |
| `ERROR_CODE_NOT_AVAILABLE` | `files are not available on this connection`: the send claims a file and the connection did not list `CAPABILITY_FILE_ATTACHMENTS` in `Identify` and `Ready` |
| `ERROR_CODE_ATTACHMENT_BLOCKED` (38) | `an attachment is blocked`: a claimed file is quarantined |
| `ERROR_CODE_NOT_AVAILABLE` | `attachments are not available on this connection`: the gateway's answer, without asking message-svc, when the connection is not attachments-active ([§4.1](#41-capability-and-fallback)); never retryable |

Retries: a `Send` sent again with the same `client_msg_id` returns the original `SendAck`,
as it always does; the uploads are claimed only once, in the transaction that stores the
message. Since a refused `Send` stores nothing, a client whose uploads expired (or were
collected) can upload the images again and send with the same `client_msg_id` and the new
ids.
Use `ERROR_CODE_ATTACHMENT_EXPIRED` as the machine-readable signal for this repair:
upload again, then resend the **same `client_msg_id`** with the replacement ids. Merely
resending the stale ids cannot help. `not your upload` and `already used` are final
validation refusals, not a reason to upload and resend automatically. Older servers
may return `ERROR_CODE_INVALID` with the expired/unknown text instead.
The SDK understands the legacy reasons `expired`, `unknown attachment` and
`expired or unknown attachment`, with or without the `invalid input: ` prefix.
The compound wording is accepted defensively; current production paths emit the
separate expired and unknown messages above.

### 4.3 Deliver, history, edits and deletes

- `Deliver.attachments` lists the message's images in the order they were sent, on the
  live path and in `FetchHistory` pages (a `HistoryPage` entry is a `Deliver`).
- Show `Attachment.thumbnail` directly. It is a WebP or a JPEG image, and its first bytes tell
  which: `RIFF....WEBP` is `image/webp`, and `FF D8 FF` is `image/jpeg`. In a browser, use a
  `data:` URL with that type ([§9.1](#91-browser)). Use `width` and `height` to reserve
  the full image's space.
- **Scan updates.** With scanning on ([§8.4](#84-content-scans-message-svc-only)), a verdict delivers
  the entry of the message again, with the same `seq`. `Attachment.scan_state` moves from `PENDING`
  to `CLEAN` or `QUARANTINED`. The entry goes to every current member who may see the message, on every
  connection. Replace the entry you hold with the same `seq`. A device that was offline gets the
  current state on its next sync or history page. A quarantined attachment carries no thumbnail.
  A pending one carries none until it is clean. An image whose digest is on the hash blocklist
  carries none in a sync or a history page.
- **Edits** change the caption only; attachments never change. A message with attachments
  may be edited to an empty caption (an empty edit of any other message is still
  refused). An edit entry carries, in `Deliver.attachments`, the attachments of the
  message it changes, so a client (and the fallback) can treat it like the message.
- **Deletes** remove the attachments and their bytes in the delete's transaction: a
  deleted entry carries no attachments, and its links stop working (`404`).
- **Sizes.** An entry with 64 KiB of text and four 8 KiB thumbnails still fits one frame
  (128 KiB), but a page of them would not. message-svc trims a `FetchHistory` page to
  what fits a frame with room to spare (112 KiB of entries), keeping the newest, and sets
  `has_more`: page on with `before_seq` as always, and expect fewer than `limit` entries.
  A sync batch (the gateway's catch-up) is likewise trimmed to 2 MiB of entries, keeping
  the oldest; the rest follows once the device acks.

### 4.4 AttachmentLink

`Request { request_id, attachment_link: { message_id, attachment_id } }` asks for a link
to one attachment of a message the caller can read. The answer is
`Response { request_id, attachment_link: { url, expires_at, url_without_signature, signature } }`:

- `url`: the relative reference of [§3.2](#32-get-v1attachmentsid), signed for the caller. Empty
  when `query` is off.
- `url_without_signature` and `signature`: the same link for a request that sends the signature in a
  header. Both are empty when `header` is off, and from an older server.
- `expires_at`: when it stops working, in microseconds by the server's clock. The lifetime
  is `PUSH_ATTACHMENT_LINK_TTL_S`, 5 minutes by default.

Links are cheap: ask for one when the image is opened, not ahead of time, and ask again
after `expires_at` or on a `403`. Errors (an `Error` frame with the `request_id`):

| `code` | When |
|---|---|
| `ERROR_CODE_TARGET_NOT_FOUND` | no such message, the message is deleted or not visible to the caller, or the attachment is not on it |
| `ERROR_CODE_NOT_MEMBER` | the caller is not a member of the message's conversation |
| `ERROR_CODE_CONVERSATION_NOT_FOUND` | the conversation does not exist |
| `ERROR_CODE_NOT_AVAILABLE` | message-svc does not have attachments enabled |
| `ERROR_CODE_INVALID` | an id that is not 16 bytes |

Code that fetches the bytes itself needs no link: see [§3.2](#32-get-v1attachmentsid).

The download re-checks what the link was issued for: the attachment is still claimed, its
message is not deleted, and the link's user may still see it.

## 5. Validation and processing

message-svc processes every upload in the `push-media` crate (no I/O, fuzzed; see
`crates/push-media/fuzz`). The client's `Content-Type` and file name play no part.

- **Type.** Recognised from the magic numbers only: PNG, JPEG, WebP and GIF. Anything
  else is refused with `415`, SVG and HTML included.
- **Size before decoding.** The dimensions are read from the header before any pixel is
  decoded: more than `PUSH_ATTACHMENT_MAX_PIXELS` (default 40 MP, width × height of the
  image or animation canvas) or a side over 16 384 px is refused with `422`
  `too_many_pixels`.
- **Decoding.** The full decode then runs under the same width, height and allocation
  limits. Animations are decoded frame by frame: at most 1 000 frames and 400 MP over all
  frames (`422` `too_many_frames`). A GIF frame outside the logical screen is refused.
  A damaged image is `422` `undecodable`.
- **Metadata.** Stripped by allowlist rewriting of the container, so pixels and
  animation frames are kept byte for byte:
  - PNG keeps the critical chunks and `tRNS`, `PLTE`, `gAMA`, `cHRM`, `sRGB`, `iCCP`,
    `sBIT`, `pHYs`, `acTL`, `fcTL`, `fdAT` (so APNG animations stay); `eXIf`, `tEXt`,
    `zTXt`, `iTXt`, `tIME` and all others are dropped.
  - JPEG keeps `APP0` (JFIF, cut to its 16-byte header, without its embedded thumbnail),
    `APP2` (ICC) and `APP14` (Adobe); `APP1` (EXIF, XMP), `APP13`, `COM` and every other
    `APPn` are dropped, GPS position included.
  - GIF keeps the graphics control and the `NETSCAPE2.0`/`ANIMEXTS1.0` loop extensions;
    comment, plain-text and other application extensions are dropped.
  - WebP keeps `VP8X`, `ICCP`, `ANIM`, `ANMF`, `ALPH`, `VP8 ` and `VP8L`, and clears the
    `VP8X` EXIF and XMP flags; `EXIF`, `XMP ` and unknown chunks are dropped. A RIFF size
    that does not match the file, or a file left without image data, is refused.
- **Orientation.** A still image whose EXIF orientation is not 1 is decoded, rotated or
  flipped upright, and re-encoded in its own format (JPEG at quality 90, PNG, or lossless
  WebP), so clients never need to read EXIF. A 16-bit or floating-point image is
  converted to 8 bits (RGB or RGBA) before it is turned, so turning never holds more than
  12 bytes per allowed pixel; its re-encoded file is 8-bit. Animated images keep their
  frames; their orientation is ignored. `width` and `height` are those of the upright image.
- **Thumbnail.** The first frame, upright, resized so its longest side is at most 160 px
  and encoded in at most 8 KiB. A lossless WebP is used when it fits, so drawings, screenshots
  and most transparent pictures stay exact. Otherwise it is a JPEG, so a photo keeps its
  colours: at quality 85, 75, 60, 45 and 30, then smaller (120, 96, 64, 48 and 32 px) until it
  fits. A JPEG has no transparency, so the picture is put on white. The thumbnail is made from
  the pixels alone and holds no metadata. Thumbnails stored before version 0.1.4 stay WebP.
- **Digest.** `sha256` is computed over the stored bytes, so a client can verify a
  download.

## 6. Quotas and limits

| Limit | Default | Scope | Refusal |
|---|---|---|---|
| Upload size | 10 MiB (`PUSH_ATTACHMENT_MAX_BYTES`) | per upload, checked by the gateway and by message-svc | `413` |
| Pixels | 40 MP, sides up to 16 384 px | per image | `422` |
| Uploads and opened upload sessions | 60 per rolling hour (`PUSH_ATTACHMENT_UPLOADS_PER_HOUR`) | per user | `429` + `Retry-After` |
| Received image bytes | 200 MiB per rolling 24 hours (`PUSH_ATTACHMENT_BYTES_PER_DAY`) | per user | `429` + `Retry-After` |
| Received file bytes | 4 times the largest file per rolling 24 hours (`PUSH_ATTACHMENT_FILE_BYTES_PER_DAY`) | per user | `429` + `Retry-After` |
| Uploads in progress | 2 (`PUSH_ATTACHMENT_UPLOADS_PER_USER`), always fewer than the places below | per user, per message-svc replica | `429`, `Retry-After: 1` |
| Uploads in progress of a person and all their agents | half of the places of the kind, 4 with the defaults, and at least the 2 above | per person, per message-svc replica | `429`, `Retry-After: 1` |
| Images being received | 8 at once (`PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS`) | per message-svc replica | `429`, `Retry-After: 1` |
| Files being received | 8 at once (`PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS`) | per message-svc replica | `429`, `Retry-After: 1` |
| Speed of a body | 8 KiB a second over 30 seconds (`PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND`, `PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS`) | per upload or chunk | `408` |
| Image decodes | 1 at once (`PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES`) | per message-svc replica | none: further uploads wait their turn |
| Attachment HTTP requests | 64 at once (`PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS`) | per gateway replica | `503` + `Retry-After: 1` |
| Downloads streaming | 4 at once | per link user, per gateway replica | `429` + `Retry-After: 1` |
| Attachments per message | 4 | per `Send` | `ERROR_CODE_INVALID` |
| Unclaimed upload lifetime | 24 hours | per upload | `ERROR_CODE_ATTACHMENT_EXPIRED` `expired` / `unknown attachment` |
| Open upload sessions | 4 (`PUSH_ATTACHMENT_UPLOAD_MAX_OPEN_SESSIONS`) | per user | `429` |
| Upload session lifetime | 24 hours (`PUSH_ATTACHMENT_UPLOAD_SESSION_TTL_SECONDS`) | per session | `410` |
| Link lifetime | 5 minutes (`PUSH_ATTACHMENT_LINK_TTL_S`) | per link | `403` |

The quotas count every upload by the bytes received (before stripping), also one that is refused or breaks off. Bytes
that a failure of the server lost do not count. An upload that brought no bytes does not count either. A user already
over a quota, or whose declared length is over it, is refused before the body is read;
the final check of both quotas runs in the transaction that stores the upload, under the
user's lock, so concurrent uploads cannot both slip under it. `Retry-After` is the time
until enough of the user's earlier uploads leave the window for this one to fit. Usage is
kept in a separate log: deleting messages does not give quota back.

## 7. Storage and lifecycle

The default is unchanged: PostgreSQL plaintext bytes, no key provider and no new chart
environment variables. Opt in independently to envelope encryption and a private
`object_store` backend: Azure Blob, S3/S3-compatible, GCS or a local directory.
The byte interface is media-independent and streamed, with authenticated byte ranges.
The public HTTP route serves whole images and, for files, HTTP Range responses.
Clients never receive a bucket URL, SAS or presigned object URL.

Metadata authorization, claims, quotas, thumbnails and plaintext SHA-256 remain in
PostgreSQL. Migration `0012` is unchanged. Additive migrations `0013` and `0014` add:

| Table | Holds |
|---|---|
| `attachments`, `attachment_uploads` | existing metadata/thumbnails and quota log |
| `attachment_data` | default/legacy plaintext bytes, deleted transactionally with metadata |
| `attachment_blob_records` | per-attachment backend, physical object UUID and optional encryption envelope |
| `attachment_blob_objects`, `attachment_blob_chunks` | bounded streaming PostgreSQL objects for the new byte path |
| `attachment_blob_deletions` | external deletion outbox, lease, retry time and attempt count |
| `attachment_blob_intents`, `attachment_blob_repair_cursors` | publication fences and resumable orphan scan progress |
| `attachment_upload_sessions`, `attachment_upload_chunks` | open resumable uploads and the staged objects of their chunks (migration `0033`) |
| `attachments.scan_lease_until`, `scanned_at`, `bytes_released_at` | the lease of a scan, when its verdict came, and when the bytes of a quarantined file were released (migration `0034`) |

Object names contain only the configured prefix and a UUID, never names, users or
conversations. Verified migration copies use fresh physical UUIDs; do not assume the
object UUID equals the attachment UUID.

- **Upload:** process the image in bounded buffers, wrap a fresh 32-byte DEK seed, and
  publish a completed ciphertext object before committing metadata, envelope and quota.
  A failed quota/metadata commit cannot acknowledge the upload. A crash can leave an
  orphan, which repair removes after the grace period.
- **Send:** claim uploads and insert the message in the same transaction, as before.
- **Message/user delete and unclaimed-upload GC:** remove metadata and its live envelope
  in the transaction. PostgreSQL bytes are removed transactionally; a database trigger
  enqueues external deletion in that same transaction, including cascades. Metadata
  authorization rejects a deleted attachment before any object read.
- **Drain:** every two seconds, replicas claim bounded batches with database leases,
  delete external bytes and acknowledge success. Failures retain the outbox entry and
  back off; another replica can recover expired leases. Store downtime delays physical
  erasure, not the message delete.
- **Repair:** an age-gated sweep runs at startup and daily, with bounded pages and
  persisted progress. It cleans objects/staging older than 24 hours with no live
  reference or publication fence. Do not share a prefix between independent databases.
- **Upload GC:** still starts after 30 seconds, then runs every ten minutes under a
  PostgreSQL advisory lock, expiring 24-hour unclaimed uploads and quota records.
- **Audit trail:** with audit on and the family `attachments`, a record names each attachment
  with its cleaned `name`, its `kind` and, for a file, its `scan_state`. With
  `attachments: bytes`, a copy row blocks the byte garbage collector until push-audit has
  copied the object. See `docs/audit-trail.md`.

### 7.1 Encryption and deletion threat model

With any key provider configured, every new byte object is encrypted before storage.
Each attachment gets a zeroized random 256-bit seed; HKDF-SHA256 derives a distinct
single-use AES-256-GCM key per segment (default 4 MiB), binding format, attachment,
position and finality. GCM uses a constant zero nonce only with those single-use keys.
The versioned header is authenticated. The envelope (wrapped seed, immutable KEK
identifier/version, cipher and segment size) lives in PostgreSQL, not in the object.
This format is **not wire-compatible** with Azure client-side encryption v2.

One wrap per upload and one unwrap per download add key-service latency. There is no
unwrapped-DEK cache: `dekCache.size` must be `0`. Key operations have bounded deadlines,
retries and per-replica concurrency. A configured provider never falls back to plaintext
when credentials, a key service or authentication fails. Segment authentication failure
terminates the download; a late failure can occur after earlier authenticated segments
have streamed. Monitor attachment failure metrics and class-only logs, never bytes or keys.

Deleting the **live** envelope prevents subsequent authorized reads of lingering
ciphertext, but is not universal crypto-erasure: database backups retain old envelopes,
provider snapshots/versioning may retain objects, and a download already holding a DEK
can finish. Anyone with an old envelope, ciphertext and access to its KEK can decrypt.
Apply retention and access controls to all three. Prefer disabled object versioning/soft
delete for disposable attachments, or explicitly bound their retention; legal retention
and recovery requirements may require a different policy. Thumbnails, text and captions
are intentionally plaintext; this is server-side encryption, not end-to-end encryption.

### 7.2 Sizing and monitoring

Streaming storage/downloads use bounded chunks and encryption segments, not a complete
image per storage request. **Image upload processing still buffers the input and processed
output** and decodes pixels. Budget at least `maxConcurrentUploads × maxBytes` for received
inputs, `maxConcurrentDecodes × 12 × maxPixels` for decode/orientation, plus processing
outputs, active streams × segment/provider buffers and the service baseline (~100 MiB).
Measure peak RSS under your image mix and concurrency; streaming does not remove decode
memory or justify reducing the default limit blindly.

PostgreSQL default storage and its backups grow with retained uploads (the default quota
allows 200 MiB per active uploader per day). Object storage moves full images out of
database backups, not metadata/thumbnails, and temporarily duplicates bytes during moves.
Budget ciphertext tags/header, staging/multipart requests, deletion backlog and provider
retention. Track outbox age/count, errors, database and bucket growth and key-service quota.

```sql
SELECT pg_size_pretty(pg_total_relation_size('messaging.attachment_data'));
SELECT pg_size_pretty(pg_total_relation_size('messaging.attachment_blob_chunks'));
SELECT pg_size_pretty(pg_total_relation_size('messaging.attachments'));
SELECT count(*), min(enqueued_at), max(attempts)
FROM messaging.attachment_blob_deletions;
```

Deletes free PostgreSQL space for reuse, not immediately back to the filesystem.
Schedule ordinary vacuum; `VACUUM FULL` shrinks files but locks the table.

## 8. Configuration

Attachments are off by default in both binaries. To enable them, set
`PUSH_ATTACHMENTS_ENABLED=true` and a link key in every message-svc replica, then
`PUSH_ATTACHMENTS_ENABLED=true` in every gateway replica. **Upgrade order:** roll out
this release of message-svc to every replica before auth-svc and the gateway, and enable
attachments in message-svc before the gateway. A new gateway refuses a `Send` with attachments on any
connection that is not attachments-active, but an old message-svc replica would accept
one and drop its attachments, and the gateway's sync relies on message-svc bounding its
batches (§4.3). Keep `PUSH_ATTACHMENT_MAX_BYTES`
the same in both, and let the ingress accept request bodies a little larger (10 MiB plus
headers). Invalid values are refused at start-up with the variable's name.

The scoped owner-link RPC and owner-signature verifier must also be present on every
message-svc replica before auth-svc starts issuing owner links.

The Helm chart sets all of these from its `attachments` values, on by default:

| Chart value | Default | Variable |
|---|---|---|
| `attachments.enabled` | `true` | `PUSH_ATTACHMENTS_ENABLED` in message-svc and the gateway |
| `attachments.maxBytes` | `10485760` | `PUSH_ATTACHMENT_MAX_BYTES` in message-svc and the gateway |
| `attachments.maxPixels` | `40000000` | `PUSH_ATTACHMENT_MAX_PIXELS` |
| `attachments.uploadsPerHour` | `60` | `PUSH_ATTACHMENT_UPLOADS_PER_HOUR` |
| `attachments.bytesPerDay` | `209715200` | `PUSH_ATTACHMENT_BYTES_PER_DAY` |
| `attachments.linkTtlSeconds` | `300` | `PUSH_ATTACHMENT_LINK_TTL_S` |
| `attachments.download.methods` | `[token, header, query]` | `PUSH_ATTACHMENT_DOWNLOAD_METHODS`, on message-svc and the gateway |
| `attachments.maxConcurrentDecodes` | `1` | `PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES` |
| `attachments.maxConcurrentUploads` | `8` | `PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS` |
| `attachments.uploadsPerUser` | `2` | `PUSH_ATTACHMENT_UPLOADS_PER_USER` |
| `attachments.uploadStallSeconds` | `30` | `PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS` |
| `attachments.uploadMinBytesPerSecond` | `8192` | `PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND` in message-svc and the gateway |
| `attachments.maxConcurrentRequests` | `64` | the gateway's `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` |

It generates `attachment-link-key` when it owns the Secret, and reads it (and
`attachment-link-key-secondary` with `secrets.overlap`) from `secrets.existingSecret` or
`secrets.volume` otherwise; it routes `/v1/attachments` (Prefix) to the gateway with its
own `ingress.attachmentAnnotations` for the body size limit. Values, the secret, the
ingress, memory and database growth:
[deployment-configuration.md](deployment-configuration.md#image-attachments); upgrading:
[deployment-upgrade.md](deployment-upgrade.md#image-attachments).

### 8.1 Byte storage and key providers (message-svc only)

The corresponding chart keys are `attachments.store.*` and `attachments.encryption.*`.
They affect message-svc only; gateway authorization, URLs and wire messages are unchanged.
Fresh installations need no migration or legacy flags.

| Variable | Default / meaning |
|---|---|
| `PUSH_ATTACHMENT_STORE` | `postgres`; chart `store.type: objectStore` emits `object-store` |
| `PUSH_ATTACHMENT_STORE_URL` | required for object storage: `az://container`, `s3://bucket/prefix`, `gs://bucket`, `file:///absolute/directory` |
| `PUSH_ATTACHMENT_STORE_PREFIX` | chart `store.objectStore.prefix: attachments/`; use a dedicated prefix per database |
| `PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT`, `PUSH_ATTACHMENT_STORE_AZURE_ENDPOINT` | Azure account name and optional endpoint override |
| `PUSH_ATTACHMENT_STORE_S3_REGION`, `PUSH_ATTACHMENT_STORE_S3_ENDPOINT` | AWS region and optional S3-compatible endpoint |
| `PUSH_ATTACHMENT_STORE_S3_PATH_STYLE`, `PUSH_ATTACHMENT_STORE_ALLOW_HTTP` | `false`; HTTP is development-only, not a way to disable TLS checking |
| `PUSH_ATTACHMENT_STORE_S3_ACCESS_KEY_FILE`, `PUSH_ATTACHMENT_STORE_S3_SECRET_KEY_FILE`, `PUSH_ATTACHMENT_STORE_S3_SESSION_TOKEN_FILE` | optional mounted credential files for S3-compatible development servers; session token optional (binary config only) |
| `PUSH_ATTACHMENT_KEY_PROVIDER` | empty; `azure-key-vault`, `aws-kms`, `gcp-kms`, `local` |
| `PUSH_ATTACHMENT_KEY_ID` | Key Vault key URL, AWS KMS key ARN/alias or GCP CryptoKey name; omit for local |
| `PUSH_ATTACHMENT_KEY_UNWRAP_IDS` | comma-separated additional trusted KEK identifiers, unwrap-only, within the configured provider |
| `PUSH_ATTACHMENT_KEY_FILE`, `PUSH_ATTACHMENT_KEY_FILE_SECONDARY` | local KEKs, each **exactly 32 binary bytes**, not base64 or newline-terminated text |
| `PUSH_ATTACHMENT_SEGMENT_BYTES` | `4194304`, allowed 1–16777216 |
| `PUSH_ATTACHMENT_KEK_MIN_RSA_BITS` | `4096`; configurable minimum 4096–16384, not an algorithm-strength equivalence |
| `PUSH_ATTACHMENT_DEK_CACHE`, `PUSH_ATTACHMENT_DEK_CACHE_TTL_S` | `0`, `300`; cache size must remain zero (TTL 1–300, reserved) |
| `PUSH_ATTACHMENT_LEGACY_PLAINTEXT` | `false`; explicitly allow old unencrypted reads during migration |
| `PUSH_ATTACHMENT_POSTGRES_FALLBACK` | `false`; allow reads whose recorded source is PostgreSQL while target is object storage |
| `PUSH_ATTACHMENT_ALLOW_UNENCRYPTED` | `false`; explicit development-only bypass of the object-store encryption requirement |

Storage configuration is validated at startup and cloud KEK properties are inspected
before serving. Readiness is not a continuous proof of private endpoint reachability;
test an upload, authorized download and deletion, not just a ready pod.

#### Cloud identities, permissions and egress

- **Azure Blob:** workload identity (`AZURE_CLIENT_ID`, `AZURE_TENANT_ID`,
  `AZURE_FEDERATED_TOKEN_FILE`), or managed identity when no federated token is configured.
  Grant container-scoped read/write/create/delete/list access (e.g. Storage Blob Data
  Contributor), not account keys or SAS.
- **Azure Key Vault:** use RSA/RSA-HSM of at least 4096 bits and only RSA-OAEP-256 for
  wrapping. Enable `wrapKey` and `unwrapKey` key operations. The identity also needs
  authenticated **key-properties read** permission to inspect type, modulus and allowed
  operations at startup and for a newly encountered version. A strict wrap/unwrap-only
  identity cannot meet that inspection requirement; RBAC/access-policy grants must
  include read/get. For example, provisioning (not the runtime identity):

  ```sh
  az keyvault key create --vault-name <vault> --name push-attachments \
    --kty RSA --size 4096 --ops wrapKey unwrapKey
  # Use --kty RSA-HSM on a compatible premium/HSM-backed vault.
  ```

  RSA-4096 is the required minimum, **not AES-256-equivalent security strength**.
  Enable vault soft delete and purge protection to protect against accidental key loss.
- **AWS:** S3 uses the standard credential chain, including IRSA/web identity, role
  credentials and shared profiles. Grant bucket list and object get/put/delete for the
  dedicated prefix; multipart creation/cleanup also needs multipart permissions.
  KMS requires an enabled symmetric `SYMMETRIC_DEFAULT` encryption key and
  `kms:DescribeKey`, `kms:Encrypt`, `kms:Decrypt`. Automatic symmetric KMS rotation
  preserves a logical key ARN; moving to a different key ARN/alias target requires a
  restart with the new target and explicit trust for the old key, followed by rewrap.
- **GCS:** use workload identity/application default credentials
  (`GOOGLE_APPLICATION_CREDENTIALS` for a mounted credential configuration when needed).
  Grant object create/get/delete/list. Cloud KMS needs encrypt/decrypt plus CryptoKey
  and CryptoKeyVersion get permission for properties validation, and an enabled
  `GOOGLE_SYMMETRIC_ENCRYPTION` AES-256 version.

For attachment-only Azure workload identity, set
`azure.workloadIdentity.clientIds.messageSvc` even when both datastores use passwords.
The existing webhook or chart injection mechanism then supplies message-svc's identity.
`serviceAccounts.messageSvcAnnotations` supports IRSA (`eks.amazonaws.com/role-arn`)
or GKE (`iam.gke.io/gcp-service-account`) annotations without Entra datastores; the
cluster's identity webhook/metadata setup remains the operator's responsibility.

With `networkPolicy.egress.enabled`, permit DNS, storage, key service and token endpoints
using `networkPolicy.egress.httpsCidrs` (TCP 443) and `extra` (raw rules, e.g. development
MinIO TCP 9000 or explicitly permitted IMDS TCP 80). These generic hooks affect all
application policies: use separate consumer policies if message-svc-only egress is
required. Kubernetes CIDR rules do not resolve FQDNs; maintain private endpoint ranges,
private DNS and provider identity endpoint ranges/proxy rules. A private Blob endpoint
does not make the Key Vault or token endpoint private automatically.

Example (existing Azure identity and private endpoints; no credentials in values):

```yaml
attachments:
  store:
    type: objectStore
    objectStore:
      url: az://attachments
      azure:
        accountName: mystorageaccount
  encryption:
    keyProvider: azure-key-vault
    keyId: https://myvault.vault.azure.net/keys/push-attachments
azure:
  workloadIdentity:
    clientIds:
      messageSvc: "<message-svc managed-identity client id>"
networkPolicy:
  egress:
    enabled: true
    httpsCidrs:
      - 10.1.0.4/32 # storage private endpoint
      - 10.1.0.5/32 # key-service private endpoint
      # Also include identity token endpoint ranges, or explicit proxy rules.
```

#### Local files and development Helm rehearsal

Source builds, including the container targets used by this rehearsal, require
**Rust 1.91.1 or newer**. Optional media/voice builds additionally require CMake;
the attachment-storage feature does not preserve the older compiler baseline.

Local KEKs use RFC3394 AES-KW. In Helm, set `attachments.storageSecrets.volume` to a
**dedicated** consumer-owned Secret/CSI/projected VolumeSource containing only
`attachment-kek` and optionally `attachment-kek-secondary` (`encryption.localSecondary`).
The chart mounts this source read-only **only into message-svc**, at
`attachments.storageSecrets.mountPath` (default `/run/push-attachment-secrets`), with
filenames from `secrets.files`. Application keys keep their independent existing source.
`store.objectStore.s3.staticCredentials: true` similarly mounts `attachment-s3-access-key`
and `attachment-s3-secret-key` from that dedicated volume. The chart never generates KEKs or embeds static store
credentials. File KEKs and store credentials are startup-loaded, even with
`secrets.reload: true`; rotate via coordinated message-svc rollouts.

**Isolation requirement:** never put attachment KEKs or static store credentials in the
global `secrets.volume` source. Existing global CSI/projected sources with
`secrets.reload: true` mount their **entire directory into every application service**;
the chart cannot filter provider contents or stop an operator referencing the same
underlying secret twice. Use a separate Secret or SecretProviderClass whose backing
objects contain only attachment storage credentials; do not reference it from the
global source. The dedicated volume does not redesign that existing reload behavior.

Layer `values-attachments-local.yaml` after `values-minikube.yaml` for the opt-in local
scenario, after creating the dedicated `push-attachment-keys` Secret with
`attachment-kek` containing exactly 32 random **binary** bytes (not a base64 string).
For example, `kubectl create secret generic push-attachment-keys
--from-file=attachment-kek=<protected-binary-key-file> -n <namespace>`; do not print or
commit that file. Application keys can remain chart-managed for this disposable
rehearsal. It uses a single replica and
`emptyDir`, so images are **lost on pod replacement**. A persistent local setup needs a
consumer PVC/VolumeSource at `store.objectStore.volume`, consistent absolute file URL/
`mountPath`, writable ownership (the chart requests pod `fsGroup: 65532` for this volume),
persistent backups and a single writer/shared filesystem
strategy; independent per-replica disks are not an object-storage substitute.

On an **already running local Docker-driver minikube profile** with its ingress-nginx
addon ready, run `pwsh -File deploy\minikube\attachment-rehearsal.ps1 -Cluster <profile>
-Build`. This optional deployed rehearsal builds the existing container targets, creates
a unique namespace/release and dedicated random binary KEK, runs `helm test` (SDK image
delivery, thumbnail, SHA-256, valid/tampered signed links), checks ciphertext headers in
the node's disposable local volume and verifies PostgreSQL contains metadata but no
attachment byte/chunk rows. It removes its namespace, including kept Secrets/PVCs, in
`finally`; it never starts a cluster or provisions cloud resources. Without `-Build`,
it requires current `push-messenger/*:dev` images already built in that profile. A missing
or stopped local profile is an explicit blocker, not evidence of deployed acceptance.

### 8.2 Image processing and signed-link settings

`push-message-svc`:

| Variable | Meaning | Default |
|---|---|---|
| `PUSH_ATTACHMENTS_ENABLED` | `true` or `false`: serve image attachments (uploads, sends with attachments, links and downloads) | `false` |
| `PUSH_ATTACHMENT_MAX_BYTES` | the largest upload in bytes, 1 to 104857600 | `10485760` (10 MiB) |
| `PUSH_ATTACHMENT_MAX_PIXELS` | the most pixels of an image, at least 1 | `40000000` |
| `PUSH_ATTACHMENT_UPLOADS_PER_HOUR` | uploads per user per rolling hour, at least 1 | `60` |
| `PUSH_ATTACHMENT_BYTES_PER_DAY` | bytes received per user per rolling 24 hours, at least 1 | `209715200` (200 MiB) |
| `PUSH_ATTACHMENT_LINK_TTL_S` | how long a download link works, 30 to 3600 seconds | `300` |
| `PUSH_ATTACHMENT_DOWNLOAD_METHODS` | the forms of download that are on, with commas between them: `token`, `header`, `query` ([§3.2](#32-get-v1attachmentsid)); another form is refused. Set it on the gateway too, to the same value | `token,header,query` |
| `PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES` | images decoded at once by this process, 1 to 64; each may hold up to 12 bytes per allowed pixel (480 MB at 40 MP), so size the pod's memory to this times that plus the uploads below | `1` |
| `PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS` | upload bodies buffered at once by this process, 1 to 256, each up to `PUSH_ATTACHMENT_MAX_BYTES`; one more is refused `RESOURCE_EXHAUSTED` `RATE_LIMITED` with `retry_after_s` 1 (the gateway's `429`, `Retry-After: 1`) | `8` |
| `PUSH_ATTACHMENT_LINK_KEY` (or `_FILE`) | the HMAC key of download links: base64 of at least 32 random bytes (`openssl rand -base64 32`) | required when attachments are enabled |
| `PUSH_ATTACHMENT_LINK_KEY_SECONDARY` (or `_FILE`) | with `PUSH_SECRET_OVERLAP=true` only: the standby link key, same rules, different from the primary; links signed with it still verify | required with overlap and a link key, refused otherwise |

**The forms of download.** The gateway and message-svc both refuse the forms that are off, and
message-svc issues links without their parts. A service does not start with an empty list or an unknown name. A change needs a
restart of both services and no migration.

- **`token` alone** is the strictest: no link exists. The owner view works with the owner's token. An
  admin who views the chats of an agent cannot open its files then, because only a link lets them in.
- **Without `query`** no URL carries a credential. A plain `<img src>` to the server then does not work.
  Load the image in code and show it from a `blob:` URL. The SDK's `attachment_link` answers
  `not_available`.
- **Without `token`** the SDK downloads through links, with the signature in a header if that is on.

Each service checks its own setting before it looks at a signature or a token. So a form works only
when it is on in both. This is what happens while the two differ, for instance during an upgrade:

| The gateway | message-svc | A download in a form that message-svc has off |
|---|---|---|
| has the form off | any version | `403` `download_method_off` from the gateway |
| has it on, 0.1.6 or later | 0.1.6 or later | `403` `download_method_off` |
| has it on, before 0.1.6 | 0.1.6 or later | `403` `forbidden`: this gateway does not know the reason. When only one of `header` and `query` is off, a link is still taken in both, because this gateway does not say which one came |
| has it on | before 0.1.6 | is served. This message-svc does not check |

The SDK asks for a link after either `403` to a download with a token.

The link key is an application secret, `attachment-link-key`, held by message-svc only:
message-svc signs links and verifies them on download, and the gateway never sees it.
It follows the same rotation rules as the internal tokens:

- With `PUSH_SECRET_OVERLAP=true`, the primary signs and both the primary and
  `PUSH_ATTACHMENT_LINK_KEY_SECONDARY` verify, in constant time, so links signed with
  either key keep working during a rotation. A link that no configured key verifies is
  answered `403`, and clients ask for a new one: at worst, a key change without overlap
  breaks the links issued in the last `PUSH_ATTACHMENT_LINK_TTL_S`.
- With `PUSH_SECRET_RELOAD=true`, the key comes from its `_FILE` and is read again while
  running, so a rotated key applies from the next link on without a restart.

`push-gateway`:

| Variable | Meaning | Default |
|---|---|---|
| `PUSH_ATTACHMENTS_ENABLED` | `true` or `false`: mount `POST /v1/attachments` and `GET /v1/attachments/{id}` beside `/v1/socket` and offer `CAPABILITY_ATTACHMENTS` in `Ready` when message-svc serves attachments too; off, clients without them see `[image]` text instead | `false` |
| `PUSH_ATTACHMENT_MAX_BYTES` | the largest upload body in bytes, refused with `413` before message-svc sees more; 1 to 104857600 | `10485760` (10 MiB) |
| `PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND` | the least speed of an upload, the same value as on message-svc. A large body gets the time that it needs | `8192` |
| `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` | attachment requests (uploads and downloads together) served at once, each until its response body is sent; one more is answered `503` with `Retry-After: 1`; 1 to 4096 | `64` |
| `PUSH_ATTACHMENT_DOWNLOAD_METHODS` | the forms of download that are taken, the same value as on message-svc; another form is refused with `403` `download_method_off` | `token,header,query` |

The gateway reaches message-svc's `Attachments` gRPC API on the existing Messaging address
with the existing `PUSH_MESSAGING_TOKEN`: there is nothing more to configure. On shutdown
the gateway stops accepting attachment requests at once; requests still running get the
same 10-second drain as WebSockets.

### 8.3 File settings (message-svc only)

Files are on by default. Files up to 250 MiB upload as a stream, and `Ready` carries
the limits. Files download with safe headers, as ranges too, and are checked against their
digest. Files can wait for a content scan ([§8.4](#84-content-scans-message-svc-only)).
Clients of an older version see the text `[file: name, size]`. Set `files.enabled` to `false`
until every client is new.

| Variable | Meaning | Default |
|---|---|---|
| `PUSH_ATTACHMENT_FILES_ENABLED` | `true` or `false`: accept files besides images; needs attachments. Clients see `CAPABILITY_FILE_ATTACHMENTS` in `Ready` | `true` |
| `PUSH_ATTACHMENT_FILES_POLICY` | `allowlist` (only the allow list), `denylist` (all but the deny list) or `any` (also unknown content) | `allowlist` |
| `PUSH_ATTACHMENT_FILES_ALLOW` | comma-separated groups and exact media types an allowlist accepts | `pdf,text,markdown,csv,json,xml,log,office,opendocument,zip,gzip,tar,7z,audio,video` |
| `PUSH_ATTACHMENT_FILES_DENY` | groups and types a denylist refuses | none |
| `PUSH_ATTACHMENT_FILES_ALWAYS_DENY` | groups and types refused under every policy | `executables,scripts,installers` |
| `PUSH_ATTACHMENT_FILES_OVERRIDE_ALWAYS_DENY` | `true` or `false`: an exact type in the allow list is accepted although it is always denied; a group never is | `false` |
| `PUSH_ATTACHMENT_MAX_FILE_BYTES` | the largest file in bytes, 1 to 262144000. At most 26214400 with the PostgreSQL byte store. push-audit streams its copies, so `audit.attachments: bytes` does not lower it | `26214400` (25 MiB) |
| `PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES` | bytes of images and files one user stores; 0 is unlimited. A refused upload is `413` `quota_exceeded` with the bytes left | `2147483648` (2 GiB) |
| `PUSH_ATTACHMENT_FILE_BYTES_PER_DAY` | file bytes received per user per rolling 24 hours, at least `PUSH_ATTACHMENT_MAX_FILE_BYTES` | four times the largest file |
| `PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST` | `true` or `false`: a file upload must carry its SHA-256 | `true` |
| `PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE` | a file of SHA-256 digests in hex, one per line, `#` starts a comment; a listed file is refused and not served. Replace the file in one step: write a new file beside it, then rename it. A half-written list can be used as it is until the next read. A mounted ConfigMap does this by itself | none |
| `PUSH_ATTACHMENT_HASH_BLOCKLIST_RELOAD_SECONDS` | how often the blocklist file is read again, 1 to 3600; a bad edit keeps the previous list | `30` |
| `PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS` | file uploads taken at once by this process, 2 to 64. Each streams in bounded buffers, or is buffered up to 100 MiB when it has no length | `8` |
| `PUSH_ATTACHMENT_UPLOADS_PER_USER` | uploads of one user at once in this process, images and files together, 1 to 16. Fewer than the places for images and than those for files | `2` |
| `PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS` | the seconds in which a body must bring the bytes of its least speed, 5 to 120. Its first byte has a third of them, at least 5 | `30` |
| `PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND` | the least speed of a body in bytes a second, 1024 to 1048576. The gateway needs the same value | `8192` |
| `PUSH_ATTACHMENT_FILES_MAX_PER_MESSAGE` | files one message carries, 1 to 20. A message always carries at most 4 images | `10` |
| `PUSH_ATTACHMENT_UPLOAD_CHUNK_BYTES` | the size of every chunk but the last of a resumable upload, 1048576 to 67108864 | `8388608` (8 MiB) |
| `PUSH_ATTACHMENT_UPLOAD_MAX_OPEN_SESSIONS` | open resumable upload sessions one user holds, 1 to 32 | `4` |
| `PUSH_ATTACHMENT_UPLOAD_CHUNK_RETRIES` | how often the bytes of one chunk may arrive in vain before they count toward the day, 1 to 20 | `4` |
| `PUSH_ATTACHMENT_UPLOAD_SESSION_TTL_SECONDS` | how long a resumable upload session lives, 60 to 604800 | `86400` |

The groups are `7z`, `archive`, `audio`, `csv`, `executables`, `gzip`, `html`, `image`, `installers`,
`json`, `log`, `markdown`, `office`, `opendocument`, `pdf`, `scripts`, `svg`, `tar`, `text`, `video`, `xml`
and `zip`. A name that is neither a group nor a media type refuses the start-up. A typo
cannot widen the policy. The chart refuses the same values. Its `attachments.files`,
`attachments.quota` and `attachments.hashBlocklist` settings map to the variables above. It
also refuses a memory limit under the decodes, the buffered uploads, the file uploads at the
smaller of the largest file and 100 MiB each, and 100 MiB together.

`Ready` carries `attachment_max_file_bytes` and the user's `attachment_quota_remaining` when
both `CAPABILITY_ATTACHMENTS` and `CAPABILITY_FILE_ATTACHMENTS` are offered. The remaining
bytes are unset when the quota is unlimited.

### 8.4 Content scans (message-svc only)

With ``PUSH_ATTACHMENT_SCAN_MODE=hook`` every new file lands **pending**: it can be sent, but not
downloaded. A worker in each message-svc replica leases the pending files, streams the bytes of
each to a webhook, and records the answer:

| Answer | Result |
|---|---|
| ``clean`` | the file is ``CLEAN`` and downloads |
| ``infected`` | the file is ``QUARANTINED`` |
| an error, a timeout, a bad status, a redirect or any other word | tried again up to the retries, then ``QUARANTINED`` |

Only the exact word ``clean`` clears a file. The check fails closed. A quarantined file answers
``403`` ``blocked_content``, and a send that claims it is refused with ``ERROR_CODE_ATTACHMENT_BLOCKED``.
A pending file answers ``409`` ``scan_pending`` to ``GET`` and ``HEAD``. Between services this is ``ERROR_CODE_SCAN_PENDING`` (39); a server from before it says ``NOT_AVAILABLE``. The sender may send a file
that is still pending. Images are scanned only with ``PUSH_ATTACHMENT_SCAN_IMAGES``. Uploads of all
kinds, buffered, streamed or resumable, are stored pending.

The verdict is recorded once. A late or repeated answer changes nothing. The entry of the message
is then delivered again to the sender and every member ([§4.3](#43-deliver-history-edits-and-deletes)).
With audit on and the family ``attachments``, the trail gets an ``attachment.scanned`` record for a
message it recorded, with the server as the actor. A quarantined file whose bytes were copied for
the trail keeps that copy: the copy is the evidence, and the deletion queue waits for it.

| Variable | Meaning | Default |
|---|---|---|
| ``PUSH_ATTACHMENT_SCAN_MODE`` | ``none`` or ``hook`` | ``none`` |
| ``PUSH_ATTACHMENT_SCAN_URL`` | the webhook; required with ``hook``, and ``https`` | none |
| ``PUSH_ATTACHMENT_SCAN_TOKEN`` | a bearer token sent to the webhook. A secret: set it from a Secret, never in the chart values | none |
| ``PUSH_ATTACHMENT_SCAN_ALLOW_HTTP`` | ``true`` accepts a plain ``http`` URL, for a scanner inside the cluster | ``false`` |
| ``PUSH_ATTACHMENT_SCAN_TIMEOUT_SECONDS`` | how long one scan may take, 1 to 3600 | ``120`` |
| ``PUSH_ATTACHMENT_SCAN_RETRIES`` | tries again after an error before the file is quarantined, 0 to 10 | ``2`` |
| ``PUSH_ATTACHMENT_SCAN_CONCURRENCY`` | files this process scans at once, 1 to 32 | ``2`` |
| ``PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS`` | days the bytes of a quarantined file are kept for an admin; 0 deletes them when the verdict comes, 0 to 365 | ``0`` |
| ``PUSH_ATTACHMENT_SCAN_IMAGES`` | ``true`` scans images too | ``false`` |

The chart's ``attachments.scan`` maps to these. The bearer token comes from the Secret named by
``attachments.scan.hook.tokenSecret`` (``name`` and ``key``). The chart refuses the values the service
refuses.

**The webhook.** message-svc sends ``POST`` with the bytes as ``application/octet-stream`` and the
attachment's id in ``X-Attachment-Id``. It never sends the name or the owner. The answer is ``200``
with JSON ``{"verdict": "clean"}`` or ``{"verdict": "infected"}``. It follows no redirect. The
scanner sees the plaintext of every file: the bytes are encrypted at rest, but not toward the
scanner. Run it inside the cluster, use ``https`` or an allowed in-cluster ``http`` URL, and with
``networkPolicy.egress.enabled`` allow message-svc to reach it and nothing else of its kind.
Cloud malware scanning of storage, such as Defender for Storage, cannot read these objects. They are
encrypted. Use a scanner that takes the plaintext, such as ClamAV behind a small REST wrapper.

**Quarantine retention.** The row of a quarantined file stays, so clients see it as blocked. Its
bytes go into the deletion queue once the retention is over: at once with ``0``. The queue is the one
that erases deleted attachments. It waits for an audit copy of the object. The release runs in every
message-svc replica whatever the scan mode, so bytes quarantined before you switched scanning off still go.

**Operation.** Migration ``0034`` adds three nullable columns and two small partial indexes to
``attachments``, and changes no data. A worker that dies leaves its lease, which runs out after the
scan and its tries; another replica then scans the file. Before you switch scanning on, stop
uploads of files or accept that files uploaded earlier stay unscanned (``scan_state`` none, as
before). Files already pending when you switch it off are scanned by the replicas that still run the
worker; switch it off only when none are left.
## 9. Client recipes

SDK support: see [docs/sdk-bindings.md](sdk-bindings.md). The recipe below uses only the
HTTP API and the WebSocket frames, so it works in any browser client.

### 9.1 Browser

It assumes the page is served from the gateway's origin (no CORS; [§3](#3-http-api)) and
a connection object like the one in [`docs/examples/calls/calls.js`](examples/calls/calls.js):
`protobuf.js` with the repository's `frame.proto`, a `send(frameObject)` method, decoded
frames (`toObject` with `enums: String, longs: Number, oneofs: true`), and the
`uuidToBytes`, `bytesToUuid` and `uuidv7` helpers from that file. `Identify` lists
`CAPABILITY_ATTACHMENTS` (2) next to any other capability, and the attach button shows
only when `Ready.capabilities` lists it.

Pick images by paste and by drag and drop. The `type` checks are only a hint for the UI:
the server decides from the bytes.

```js
const CAPABILITY_ATTACHMENTS = 2;

composer.addEventListener("paste", (event) => {
  const images = [...event.clipboardData.items]
    .filter((item) => item.kind === "file" && item.type.startsWith("image/"))
    .map((item) => item.getAsFile());
  if (images.length > 0) {
    event.preventDefault();
    attach(images);
  }
});

dropZone.addEventListener("dragover", (event) => event.preventDefault());
dropZone.addEventListener("drop", (event) => {
  event.preventDefault();
  attach([...event.dataTransfer.files].filter((file) => file.type.startsWith("image/")));
});
```

Upload each file. The body is the `File` itself; `fetch` streams it.

```js
class UploadError extends Error {}

async function upload(file) {
  const response = await fetch(`${apiBase}/v1/attachments`, {
    method: "POST",
    headers: { Authorization: `Bearer ${accessToken}` },
    body: file,
  });
  if (response.status === 201) return response.json(); // { attachment_id, expires_at }
  const body = await response.json().catch(() => ({}));
  const error = new UploadError(body.message ?? `upload failed (${response.status})`);
  error.status = response.status;
  error.code = body.error; // "too_large", "unsupported_type", "rate_limited", ...
  error.retryAfterS = Number(response.headers.get("Retry-After")) || null;
  throw error;
}
```

On `401` refresh the access token and retry; on `429` and `503` wait `Retry-After`
seconds; `413`, `415` and `422` are final for that file: tell the user.

Send the message with the uploads, at most four, in display order. Choose the
`client_msg_id` once and reuse it on every retry of this message.

```js
async function sendImages(conversationId, files, caption) {
  const uploads = [];
  for (const file of files.slice(0, 4)) uploads.push(await upload(file));
  const clientMsgId = uuidv7();
  connection.send({
    send: {
      client_msg_id: uuidToBytes(clientMsgId),
      conversation_id: uuidToBytes(conversationId),
      content_type: "CONTENT_TYPE_TEXT",
      body: new TextEncoder().encode(caption ?? ""),
      attachments: uploads.map((u) => ({ attachment_id: uuidToBytes(u.attachment_id) })),
    },
  });
  return clientMsgId; // matched by SendAck.client_msg_id, or Error.client_msg_id
}
```

If the `Error` for it is `ERROR_CODE_INVALID` with `expired` or `unknown attachment`
(for example after the page was left open for a day), upload the files again and send
with the same `client_msg_id`.

Show the thumbnails of a `Deliver` (live or from history) at once:

```js
function base64(bytes) {
  let text = "";
  for (const byte of bytes) text += String.fromCharCode(byte);
  return btoa(text);
}

// The thumbnail is a WebP or a JPEG: a JPEG starts with FF D8 FF.
function thumbnailUrl(bytes) {
  const type = bytes[0] === 0xff && bytes[1] === 0xd8 ? "image/jpeg" : "image/webp";
  return `data:${type};base64,${base64(bytes)}`;
}

function renderAttachments(deliver, container) {
  for (const attachment of deliver.attachments ?? []) {
    const img = document.createElement("img");
    img.src = thumbnailUrl(attachment.thumbnail);
    img.width = Math.min(160, attachment.width);
    img.alt = "image";
    img.onclick = () => openFull(attachment);
    container.append(img);
  }
}
```

Fetch the full image with the access token when the user opens it. The URL holds no credential, so no
log on the way can leak one:

```js
async function fetchFull(attachment) {
  const id = bytesToUuid(attachment.attachment_id);
  const response = await fetch(`${apiBase}/v1/attachments/${id}`, {
    headers: { Authorization: `Bearer ${accessToken}` },
  });
  if (!response.ok) throw new Error(`download failed (${response.status})`);
  return response.blob();
}

async function openFull(attachment) {
  const blob = await fetchFull(attachment);
  window.open(URL.createObjectURL(blob), "_blank");
}
```

On `401` refresh the access token and retry. A `404` means the image is gone (its message was
deleted): remove it from the view. Optionally compare the SHA-256 of the blob
(`crypto.subtle.digest("SHA-256", await blob.arrayBuffer())`) with `attachment.sha256`.

An `<img src>` cannot send a token. For that, ask for a link and resolve it against the gateway's
origin. A `403` shows only as an `error` event, so ask for a new link on `error` before giving up:

```js
let nextRequestId = 1;
const pending = new Map(); // request_id -> { resolve, reject }

// Call from the connection's frame handler.
function onFrame(frame) {
  if (frame.body === "response" && pending.has(frame.response.request_id)) {
    pending.get(frame.response.request_id).resolve(frame.response);
    pending.delete(frame.response.request_id);
  } else if (frame.body === "error" && pending.has(frame.error.request_id)) {
    pending.get(frame.error.request_id).reject(new Error(`${frame.error.code}: ${frame.error.message}`));
    pending.delete(frame.error.request_id);
  }
}

function request(body) {
  const request_id = nextRequestId++;
  return new Promise((resolve, reject) => {
    pending.set(request_id, { resolve, reject });
    connection.send({ request: { request_id, ...body } });
  });
}

async function attachmentLink(messageId, attachmentId) {
  const response = await request({
    attachment_link: { message_id: messageId, attachment_id: attachmentId },
  });
  const { url, expires_at } = response.attachment_link;
  return { url: new URL(url, apiBase).href, expiresAt: expires_at };
}
```

### 9.2 Browser: files

A file goes through the same route as an image with a `Content-Disposition` header and the
SHA-256 of its bytes in `Content-Digest` ([§3.1](#31-post-v1attachments)). The server checks
the digest, so a file that breaks in transit is refused with `digest_mismatch` and stores
nothing. Read the largest file from `Ready.attachment_max_file_bytes` first.

```js
async function digestHeader(blob) {
  const hash = await crypto.subtle.digest("SHA-256", await blob.arrayBuffer());
  return `sha-256=:${base64(new Uint8Array(hash))}:`;
}

async function uploadFile(file) {
  const name = encodeURIComponent(file.name);
  const response = await fetch(`${apiBase}/v1/attachments`, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${accessToken}`,
      "Content-Digest": await digestHeader(file),
      "Content-Disposition": `attachment; filename*=UTF-8''${name}`,
    },
    body: file, // fetch sends its Content-Length, so the server streams it
  });
  if (response.status === 201) return response.json(); // { attachment_id, expires_at }
  const body = await response.json().catch(() => ({}));
  throw Object.assign(new UploadError(body.message ?? "upload failed"), {
    status: response.status,
    code: body.error, // "type_not_allowed", "quota_exceeded", "digest_mismatch", ...
  });
}
```

Send the message as for images, with the ids of the uploads in `attachments`, up to ten
files and four images together. A file above 8 MiB, or on a bad network, uses a resumable
session ([§3.1, Resumable uploads](#resumable-uploads)). Every chunk carries its own digest:

```js
async function uploadInChunks(file) {
  const headers = { Authorization: `Bearer ${accessToken}` };
  const open = await fetch(`${apiBase}/v1/attachments/uploads`, {
    method: "POST",
    headers: {
      ...headers,
      "Upload-Length": String(file.size),
      "Content-Digest": await digestHeader(file),
      "Content-Disposition": `attachment; filename*=UTF-8''${encodeURIComponent(file.name)}`,
    },
  });
  const { upload_id: id, chunk_size: size } = await open.json();
  const url = `${apiBase}/v1/attachments/uploads/${id}`;
  for (;;) {
    // After a break, ask where the server stands.
    const head = await fetch(url, { method: "HEAD", headers });
    const offset = Number(head.headers.get("Upload-Offset"));
    if (offset >= file.size) break;
    const chunk = file.slice(offset, offset + size);
    const put = await fetch(`${url}?offset=${offset}`, {
      method: "PUT",
      headers: { ...headers, "Content-Digest": await digestHeader(chunk) },
      body: chunk,
    });
    if (!put.ok && put.status !== 409) throw new UploadError(`chunk failed (${put.status})`);
  }
  const done = await fetch(`${url}/complete`, { method: "POST", headers });
  return done.json(); // { attachment_id, expires_at }
}
```

A file with a scan pending shows as waiting: its download answers `409` `scan_pending`, and the
`Deliver` that follows the verdict has the new `scan_state`. A `quarantined` file is never
downloadable (`403` `blocked_content`).

Download with `fetchFull` of [§9.1](#91-browser) and check the digest the server sends. The
response has `Content-Digest` of its bytes. Compare it with the SHA-256 the message carries,
which the server cannot change after the fact:

```js
async function downloadFile(attachment) {
  const blob = await fetchFull(attachment);
  const hash = await crypto.subtle.digest("SHA-256", await blob.arrayBuffer());
  const same = new Uint8Array(hash).every((byte, i) => byte === attachment.sha256[i]);
  if (!same) throw new Error("the file does not match its SHA-256: do not open it");
  return blob;
}
```

A file downloads with `Content-Disposition: attachment` and `nosniff`. Save it under the
name in `attachment.file_name`, which the server has cleaned, and never open it as a page.

## 10. Migration, rotation and recovery

### 10.1 Move existing bytes, or encrypt PostgreSQL in place

Back up the database, objects and keys first; validate restore access in a disposable
environment. Apply the additive schema migrations with the normal release rollout.
Keep old binaries from writing during the change: all message-svc replicas must
understand explicit backend/envelope records before enabling a new byte path.

1. Provision the private destination, identity/permissions and KEK. For an existing
   deployment moving to objects, deploy `store.type: objectStore` with
   `store.postgresFallback: true` and `encryption.legacyPlaintext: true`. New uploads go
   to the encrypted target; old records remain readable from PostgreSQL.
   To encrypt in place, keep `store.type: postgres`, configure a key provider and enable
   `legacyPlaintext`; PostgreSQL fallback is unnecessary.
2. Run the new binary with the **same database, storage, key and identity configuration**
   as message-svc (including file mounts and network access):

   ```sh
   push-message-svc attachments migrate-store --to object-store
   # Or, for encryption without moving off PostgreSQL:
   push-message-svc attachments migrate-store --to postgres
   ```

   `--to` must match `PUSH_ATTACHMENT_STORE`; it does not supply missing configuration.
   The command needs database credentials, not gateway/internal application tokens or
   Redis. This is an operator invocation, not the chart's ordinary schema-migration Job.
3. The command scans batches of 100, copies with a fresh DEK/generation, reads back and
   checks plaintext length/SHA-256, then compare-and-swaps the metadata reference.
   It releases the source only after commit; concurrent deletion wins safely.
   Interrupt/restart using the same configuration: already-migrated rows are verified
   and skipped. Progress reports counts/bytes, never contents. Retain the source config
   until its deletion backlog has drained.
4. Repeat the command to completion, test signed downloads of old and new uploads and
   check for remaining source/plaintext records:

   ```sql
   SELECT coalesce(r.backend, 'postgres-legacy') AS backend,
          (r.envelope IS NOT NULL) AS encrypted, count(*)
   FROM messaging.attachments a
   LEFT JOIN messaging.attachment_blob_records r ON r.id = a.id
   GROUP BY 1, 2;
   SELECT count(*) FROM messaging.attachment_data;
   SELECT count(*) FROM messaging.attachment_blob_deletions;
   ```

5. Once no source/plaintext records remain and the relevant cleanup has completed,
   disable `store.postgresFallback` and `encryption.legacyPlaintext` and roll every
   replica. Check signed downloads again. New installations start with both off.

Neither flag means “try any store if an encrypted object is corrupt or missing”:
the recorded location is authoritative; missing/corrupt target data is an error,
not a downgrade. Never switch to the old default chart/binary to roll back a completed
move: it cannot interpret the encrypted records. Preserve the current binary and keys.
The current command is not a generic reverse mover: a PostgreSQL target does not build
an external source adapter. Recovery to the old layout therefore needs a separately
verified reverse-copy procedure or coordinated pre-migration database/object restore;
do not assume that changing `--to` alone moves object-store rows back.
Do not delete source buckets or disable source credentials until all old references and
outbox work are gone. A database restore also needs the matching objects and KEKs;
database-only restore is insufficient with external storage.

### 10.2 Rotate a KEK without rewriting image objects

- **Azure/GCP:** use a versionless key identifier to follow the current version for new
  wraps. Existing envelopes retain their immutable version. Keep old versions enabled
  and accessible. Startup/new-version validation still requires properties-read access.
- **Local:** create a new random 32-byte primary file, retain the previous primary as
  `PUSH_ATTACHMENT_KEY_FILE_SECONDARY` (`encryption.localSecondary: true`), and restart
  every message-svc replica before running rewrap. Only one secondary is supported;
  finish a rotation before starting another.
- **Different cloud key id:** list the old trusted key in `unwrapKeyIds`, configure the
  new `keyId`, and restart all writers. This is within one configured provider;
  the list does not transparently combine Azure/AWS/GCP key providers.

Then run with the new production target configuration:

```sh
push-message-svc attachments rewrap
```

Rewrap unwraps/wraps only 32-byte seeds and compare-and-swaps envelopes, not image
objects. It is batched and resumable. Repeat until no live envelope references the old
key id/version (inspect counts locally without exporting envelope bodies), and test old
and new signed downloads. **Backups still contain envelopes using the old KEK.**
Keep old versions/secondary files recoverable for the full backup retention/restore
window, even after live rewrap completes. Disabling/deleting them earlier deliberately
breaks those restores; key purge/loss is irreversible. Key-service soft delete/purge
protection is recommended even if object soft delete is disabled.

## 11. Storage validation

The existing local/default PostgreSQL scenario remains unchanged. Encrypted local/MinIO
tests are explicit opt-ins outside CI and require Docker for PostgreSQL and Redis:

```sh
cargo test -p push-smoke --test blob_images --locked encrypted_local_images -- --ignored --nocapture
```

For MinIO, `.github/workflows/ci.yml`'s `attachment-storage` job builds the disposable
server from the immutable upstream commit in
`deploy/docker/minio-smoke.Dockerfile`, starts it on loopback, waits for readiness and
creates a disposable bucket using synthetic credentials. This avoids discontinued
upstream binary/image downloads. It sets:

```text
PUSH_BLOB_MINIO_BUCKET
PUSH_BLOB_MINIO_ENDPOINT
PUSH_BLOB_MINIO_ACCESS_KEY_FILE
PUSH_BLOB_MINIO_SECRET_KEY_FILE
```

Run against your own **disposable** loopback bucket with those variables set:

```sh
cargo test -p push-blob --test contract --locked minio_contract -- --ignored --nocapture
cargo test -p push-smoke --test blob_images --locked -- --ignored --nocapture --test-threads 1
```

The raw MinIO contract covers no-overwrite publication, failed/aborted writes, ranges,
listing and idempotent deletion. The whole-stack local/MinIO tests send a PNG through
the SDK/gateway, verify delivery/thumbnail, SHA-256 and signed links/tampered-link refusal,
inspect raw ciphertext, assert no `attachment_data` bytes, and delete metadata to verify
eventual object removal. They do not prove cloud identity/RBAC or private networking.
`deploy/helm/test-chart.ps1` includes storage render/validation tests, identity injection,
key-file isolation and default storage omission; the local Helm overlay can also be exercised
with minikube's normal image-enabled smoke.

**External Azure acceptance remains a deployment-owner task**, with authorized real
resources: private Blob and key-service endpoints/DNS, actual workload identity,
container-scoped storage access, RSA-4096 key with properties-read + wrap/unwrap,
signed upload/delivery/download/delete, direct ciphertext inspection, version rotation
and rewrap, migration with no remaining source bytes, and restore/retention checks.
Emulators/fakes and a ready pod are not acceptance evidence for these conditions.
