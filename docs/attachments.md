# Image attachments

Messages can carry up to four images. A client uploads each image over HTTPS, then sends
a text message (the caption, which may be empty) that references the uploads. Every
recipient gets a small inline thumbnail with the message and loads the full image on
demand through a short-lived signed link. Design:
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

## 1. Status

| Part | Status |
|---|---|
| Protocol (`Send.attachments`, `Deliver.attachments`, `CAPABILITY_ATTACHMENTS`, `AttachmentLink`), the gateway's HTTP routes, message-svc's validation, storage, quotas and garbage collection | available in this release, **off by default** in both services ([§8](#8-configuration)) |
| push-sdk, the C and Node bindings | SDK support: see [docs/sdk-bindings.md](sdk-bindings.md). Opt in with `attachments: true` in the client config (Rust: `Config::attachments`) once your UI renders attachments; without it you receive the `[image]` text fallback |
| The agent bridge | the owner's images reach the backend (Coda as images), and the backend sends images with `send_image`: [docs/agent-bridge.md §25](agent-bridge.md#25-images) |
| The Helm chart | available, **on by default** (`attachments.enabled: true`): the `attachments.*` values, the `attachment-link-key` secret (message-svc only), the `/v1/attachments` Ingress and the smoke test's images scenario; see [docs/deployment-configuration.md](deployment-configuration.md#image-attachments) |

Only images ship (PNG, JPEG, WebP and GIF). Nothing in the protocol or the storage is
specific to images, so documents, audio and video can follow without a protocol break.

## 2. Flow

1. **Upload.** The client posts the image bytes to `POST /v1/attachments` with its access
   token ([§3.1](#31-post-v1attachments)). message-svc checks the type from the bytes,
   checks the dimensions, strips metadata, applies the EXIF orientation, makes a WebP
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
4. **Link.** To show the full image, the client asks for a link with an `AttachmentLink`
   request ([§4.4](#44-attachmentlink)). The answer is a relative URL, signed for this user
   and valid for 5 minutes by default.
5. **Download.** The client resolves the URL against the gateway's HTTP origin and fetches
   it with no token ([§3.2](#32-get-v1attachmentsid)). After the link expires, the client
   asks for a new one.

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
The whole upload must finish within 5 minutes.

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
| `408` | `timeout` | the upload took longer than its deadline |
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

### 3.2 `GET /v1/attachments/{id}`

The link from `AttachmentLinkReply.url` ([§4.4](#44-attachmentlink)) is a relative
reference:

```
/v1/attachments/<uuid>?exp=<µs>&u=<user uuid>&sig=<base64url>
```

Resolve it against the gateway's HTTP origin (the host serving `/v1/socket`, with `https`
for `wss`), for example `new URL(url, "https://chat.example.com")`. Use it as it is: do not
rebuild or reorder the query. `exp` is the expiry in microseconds, `u` the user the link
was issued to and `sig` the HMAC-SHA256 signature over the attachment id, `exp` and `u`
(base64url without padding). The signature is what authorizes the request: the download
takes no `Authorization` header and no cookie. Anyone who holds the URL can fetch the
image until it expires, so do not log or share links. Owner-view links
([§3.3](#33-agent-owner-message-attachments)) use an opaque
`sig=owner.<owner UUID>.<MAC>` and `u=<agent UUID>` instead: the signature binds both
identities and downloads re-check current ownership and the agent's message visibility.
Do not parse or construct either form of signature in clients.

Success is `200 OK`, the image streamed with these headers:

| Header | Value |
|---|---|
| `Content-Type` | the stored type (`image/png`, `image/jpeg`, `image/webp` or `image/gif`) |
| `Content-Length` | the stored size, equal to `Attachment.size` |
| `Content-Disposition` | `inline` |
| `X-Content-Type-Options` | `nosniff` |
| `Content-Security-Policy` | `default-src 'none'; img-src 'self'` |
| `Cache-Control` | `private, max-age=<seconds left of the link>` |
| `Cross-Origin-Resource-Policy` | `same-site` |

The bytes hash to `Attachment.sha256`. The body must be sent within what is left of the
link's lifetime, at least 60 seconds and at most 10 minutes; a body still streaming then
is cut off (the response ends with an error rather than short).

Errors:

| Status | `error` | When |
|---|---|---|
| `403` | `forbidden` | the signature is wrong, the link has expired, or a query parameter is missing or malformed: ask for a new link |
| `404` | `not_found` | the path is not a UUID, the attachment does not exist or was deleted, its message was deleted, or the link's user can no longer see the message |
| `429` | `rate_limited` | the link's user already has 4 downloads streaming from this gateway; `Retry-After: 1` |
| `503` | `unavailable` | too many attachment requests at once, or message-svc is unreachable; `Retry-After: 1` |

### 3.3 Agent-owner message attachments

The authenticated agent-owner messages endpoint,
`GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages`, retains its
fallback body (`[image]` / `[n images]` plus the masked caption) and image count.
Its additive `attachment_metadata` array exposes each image's `attachment_id`,
`media_type`, `size`, `width`, `height`, `thumbnail` and `sha256`.
`attachment_id` is a UUID string; `thumbnail` and `sha256` use standard padded base64.
The existing numeric `attachments` field is unchanged.
Deleted entries have an empty `attachment_metadata` array.

To open one image, the owner uses the authenticated REST route:

```
GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link
Authorization: Bearer <owner access token>
```

Like the other agent-management routes, this is served by auth-svc; the resulting
download URL is served by the gateway.
Success is `200` with `{"url":"…","expires_at":1765400000000000}`, matching
`AttachmentLinkReply`. Resolve `url` and download as in [§3.2](#32-get-v1attachmentsid);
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
  bytes thumbnail = 6;             // image/webp, longest side ≤ 160 px, ≤ 8 KiB
  bytes sha256 = 7;                // SHA-256 of the stored image, 32 bytes
}

message AttachmentLink {           // Request.attachment_link = 26
  bytes message_id = 1;
  bytes attachment_id = 2;
}

message AttachmentLinkReply {      // Response.attachment_link = 15
  string url = 1;                  // relative: /v1/attachments/<uuid>?exp&u&sig
  int64 expires_at = 2;            // µs, server clock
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

### 4.2 Send

A `Send` with a non-empty `attachments` list follows these rules; a `Send` without
attachments keeps the existing rules.

- `content_type` must be `CONTENT_TYPE_TEXT`. Its `body` is the caption and may be empty;
  a non-empty caption is checked as any text message.
- At most 4 attachments, all distinct, in display order.
- Every upload must be the sender's own, unclaimed (not used by another message) and
  unexpired (uploaded less than 24 hours ago).

A refusal is an `Error` frame carrying the `client_msg_id`, and stores nothing:

| `code` | `message` |
|---|---|
| `ERROR_CODE_INVALID` | `only a text message carries attachments` |
| `ERROR_CODE_INVALID` | `a message carries at most 4 attachments` |
| `ERROR_CODE_INVALID` | `an attachment is referenced twice` |
| `ERROR_CODE_ATTACHMENT_EXPIRED` (35) | `invalid input: expired` or `invalid input: unknown attachment` (expired, missing or already collected upload); existing diagnostic text is retained |
| `ERROR_CODE_INVALID` | `invalid input: not your upload`, `invalid input: already used` |
| `ERROR_CODE_INVALID` | an `attachment_id` that is not 16 bytes |
| `ERROR_CODE_NOT_AVAILABLE` | `attachments are not available on this server` |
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
- Show `Attachment.thumbnail` directly: it is a WebP image (a `data:image/webp;base64,…`
  URL in a browser). Use `width` and `height` to reserve the full image's space.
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
`Response { request_id, attachment_link: { url, expires_at } }`:

- `url`: the relative reference of [§3.2](#32-get-v1attachmentsid), signed for the caller.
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
  and encoded as WebP of at most 8 KiB: lossless first, then quantised to 256, 64, 16 and
  4 colours, then smaller (120, 96, 64, 48 and 32 px) until it fits.
- **Digest.** `sha256` is computed over the stored bytes, so a client can verify a
  download.

## 6. Quotas and limits

| Limit | Default | Scope | Refusal |
|---|---|---|---|
| Upload size | 10 MiB (`PUSH_ATTACHMENT_MAX_BYTES`) | per upload, checked by the gateway and by message-svc | `413` |
| Pixels | 40 MP, sides up to 16 384 px | per image | `422` |
| Uploads | 60 per rolling hour (`PUSH_ATTACHMENT_UPLOADS_PER_HOUR`) | per user | `429` + `Retry-After` |
| Received bytes | 200 MiB per rolling 24 hours (`PUSH_ATTACHMENT_BYTES_PER_DAY`) | per user | `429` + `Retry-After` |
| Uploads in progress | 2 | per user, per message-svc replica | `429`, `Retry-After: 1` |
| Uploads being received | 8 at once (`PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS`) | per message-svc replica | `429`, `Retry-After: 1` |
| Image decodes | 1 at once (`PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES`) | per message-svc replica | none: further uploads wait their turn |
| Attachment HTTP requests | 64 at once (`PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS`) | per gateway replica | `503` + `Retry-After: 1` |
| Downloads streaming | 4 at once | per link user, per gateway replica | `429` + `Retry-After: 1` |
| Attachments per message | 4 | per `Send` | `ERROR_CODE_INVALID` |
| Unclaimed upload lifetime | 24 hours | per upload | `ERROR_CODE_ATTACHMENT_EXPIRED` `expired` / `unknown attachment` |
| Link lifetime | 5 minutes (`PUSH_ATTACHMENT_LINK_TTL_S`) | per link | `403` |

The quotas count every upload message-svc stores, by the bytes received (before
stripping). A user already over a quota is refused before the image is read;
the final check of both quotas runs in the transaction that stores the upload, under the
user's lock, so concurrent uploads cannot both slip under it. `Retry-After` is the time
until enough of the user's earlier uploads leave the window for this one to fit. Usage is
kept in a separate log: deleting messages does not give quota back.

## 7. Storage and lifecycle

Migration `0012_attachments.sql` adds three tables to the `messaging` schema of the
`push_messaging` database. It only adds tables, so it changes no existing data.

| Table | Holds |
|---|---|
| `attachments` | one row per upload: uploader, media type, size, dimensions, SHA-256, thumbnail, `created_at`; once claimed, its conversation, message, position (`ordinal`) and `claimed_at` |
| `attachment_data` | the stored image bytes (`bytea`), one row per attachment, deleted with it (`ON DELETE CASCADE`); metadata reads never touch it |
| `attachment_uploads` | the quota log: user, time and bytes received per upload |

Lifecycle:

- **Upload** inserts an unclaimed `attachments` row, its `attachment_data` row and a quota
  log row.
- **Send** claims the uploads (locking their rows, checking owner, unclaimed and age) in
  the same transaction that stores the message: either both happen or neither.
- **Message delete** deletes the message's attachments and their bytes in the delete's
  transaction.
- **User delete** deletes every attachment the user uploaded, the images in messages they
  sent included, and their quota log.
- **Garbage collection** runs in every message-svc replica 30 seconds after start-up and
  then every 10 minutes; a PostgreSQL advisory lock lets only one replica work at a time.
  It deletes unclaimed uploads older than 24 hours and quota log rows older than 24 hours.

Images live in PostgreSQL, so the database grows with them, up to the byte quota per
active uploader per day (with the defaults, 200 MiB each). Watch it and size the volume
and backups accordingly:

```sql
-- the stored images
SELECT pg_size_pretty(pg_total_relation_size('messaging.attachment_data'));
-- metadata and thumbnails
SELECT pg_size_pretty(pg_total_relation_size('messaging.attachments'));
```

Deleted rows free space for reuse inside PostgreSQL; the files shrink only after a
`VACUUM FULL` (which locks the table).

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
| `attachments.maxConcurrentDecodes` | `1` | `PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES` |
| `attachments.maxConcurrentUploads` | `8` | `PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS` |
| `attachments.maxConcurrentRequests` | `64` | the gateway's `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` |

It generates `attachment-link-key` when it owns the Secret, and reads it (and
`attachment-link-key-secondary` with `secrets.overlap`) from `secrets.existingSecret` or
`secrets.volume` otherwise; it routes `/v1/attachments` (Prefix) to the gateway with its
own `ingress.attachmentAnnotations` for the body size limit. Values, the secret, the
ingress, memory and database growth:
[deployment-configuration.md](deployment-configuration.md#image-attachments); upgrading:
[deployment-upgrade.md](deployment-upgrade.md#image-attachments).

`push-message-svc`:

| Variable | Meaning | Default |
|---|---|---|
| `PUSH_ATTACHMENTS_ENABLED` | `true` or `false`: serve image attachments (uploads, sends with attachments, links and downloads) | `false` |
| `PUSH_ATTACHMENT_MAX_BYTES` | the largest upload in bytes, 1 to 104857600 | `10485760` (10 MiB) |
| `PUSH_ATTACHMENT_MAX_PIXELS` | the most pixels of an image, at least 1 | `40000000` |
| `PUSH_ATTACHMENT_UPLOADS_PER_HOUR` | uploads per user per rolling hour, at least 1 | `60` |
| `PUSH_ATTACHMENT_BYTES_PER_DAY` | bytes received per user per rolling 24 hours, at least 1 | `209715200` (200 MiB) |
| `PUSH_ATTACHMENT_LINK_TTL_S` | how long a download link works, 30 to 3600 seconds | `300` |
| `PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES` | images decoded at once by this process, 1 to 64; each may hold up to 12 bytes per allowed pixel (480 MB at 40 MP), so size the pod's memory to this times that plus the uploads below | `1` |
| `PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS` | upload bodies buffered at once by this process, 1 to 256, each up to `PUSH_ATTACHMENT_MAX_BYTES`; one more is refused `RESOURCE_EXHAUSTED` `RATE_LIMITED` with `retry_after_s` 1 (the gateway's `429`, `Retry-After: 1`) | `8` |
| `PUSH_ATTACHMENT_LINK_KEY` (or `_FILE`) | the HMAC key of download links: base64 of at least 32 random bytes (`openssl rand -base64 32`) | required when attachments are enabled |
| `PUSH_ATTACHMENT_LINK_KEY_SECONDARY` (or `_FILE`) | with `PUSH_SECRET_OVERLAP=true` only: the standby link key, same rules, different from the primary; links signed with it still verify | required with overlap and a link key, refused otherwise |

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
| `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` | attachment requests (uploads and downloads together) served at once, each until its response body is sent; one more is answered `503` with `Retry-After: 1`; 1 to 4096 | `64` |

The gateway reaches message-svc's `Attachments` gRPC API on the existing Messaging address
with the existing `PUSH_MESSAGING_TOKEN`: there is nothing more to configure. On shutdown
the gateway stops accepting attachment requests at once; requests still running get the
same 10-second drain as WebSockets.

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

function renderAttachments(deliver, container) {
  for (const attachment of deliver.attachments ?? []) {
    const img = document.createElement("img");
    img.src = `data:image/webp;base64,${base64(attachment.thumbnail)}`;
    img.width = Math.min(160, attachment.width);
    img.alt = "image";
    img.onclick = () => openFull(deliver.message_id, attachment);
    container.append(img);
  }
}
```

Request a link when the user opens an image, resolve it against the gateway's origin, and
ask for a new one when it has expired or the download answers `403`:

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

const links = new Map(); // attachment uuid -> { url, expiresAt }

async function fetchFull(messageId, attachment) {
  const key = bytesToUuid(attachment.attachment_id);
  for (let attempt = 0; attempt < 2; attempt += 1) {
    let link = links.get(key);
    // expires_at is µs by the server's clock; renew a little early.
    if (!link || link.expiresAt / 1000 < Date.now() + 10_000) {
      link = await attachmentLink(messageId, attachment.attachment_id);
      links.set(key, link);
    }
    const response = await fetch(link.url);
    if (response.ok) return response.blob();
    links.delete(key);
    if (response.status !== 403) throw new Error(`download failed (${response.status})`);
  }
  throw new Error("download refused");
}

async function openFull(messageId, attachment) {
  const blob = await fetchFull(messageId, attachment);
  window.open(URL.createObjectURL(blob), "_blank");
}
```

A `404` means the image is gone (its message was deleted): remove it from the view.
Optionally compare the SHA-256 of the blob
(`crypto.subtle.digest("SHA-256", await blob.arrayBuffer())`) with `attachment.sha256`.
The link URL can also be used directly as an `<img src>` on a page of the same site, but
then a `403` shows only as an `error` event, so renew the link on `error` before giving
up.
