# Image attachments: design

Status: decided (autonomous implementation of the "REQUEST PUSH images" change request,
2026-12-09). Base: main at c7c1c3c.

Images travel separately from messages: a client uploads an image over HTTPS, then sends a
message that references the upload. Each message carries a small inline thumbnail.
Recipients load the full image on demand through a short-lived signed link. Only images ship
now, but nothing in the protocol or storage is specific to images. Documents, audio and
video can be added later without a protocol break.

## 1. Protocol (push.v1, frame.proto)

The release uses field 18, reserved until now for attachments, and keeps every other field
number unchanged.

- `AttachmentRef { bytes attachment_id = 1; }` on `Send.attachments = 18`, at most 4 per
  message.
- `Attachment { attachment_id, media_type, size, width, height, thumbnail, sha256 }`
  (fields 1 to 7) on `Deliver.attachments = 18`. `HistoryPage` entries are `Deliver`, so
  history carries attachments with no further change.
- `Capability.CAPABILITY_ATTACHMENTS = 2`. message-svc lists it in `IdentifyResponse` when
  attachments are enabled. The gateway offers it in `Ready` when message-svc serves it and
  the gateway's HTTP attachment routes are on.
- `Request.attachment_link = 26 (AttachmentLink { message_id, attachment_id })` is answered
  by `Response.attachment_link = 15 (AttachmentLinkReply { url, expires_at })`.

Rules:

- A message with attachments must be `CONTENT_TYPE_TEXT`; its body (the caption) may be
  empty. A message without attachments keeps today's rules.
- Every referenced upload must be the sender's own, unclaimed and unexpired. The ids must
  be distinct, and a message can reference at most 4. Any violation is `INVALID` and names
  the problem. If the server has attachments disabled, a Send with attachments is
  `NOT_AVAILABLE`.
- A Send retry (same `client_msg_id`) returns the original receipt, just as it does today.
  The claim happens only once.
- An edit changes the caption only. A message that has attachments may be edited to an
  empty caption. An edit entry carries, in `Deliver.attachments`, the attachments of the
  message it changes (an edit never changes them), so the fallback below labels it the
  same way as the message.
- Fallback for older clients: when a connection did not list `CAPABILITY_ATTACHMENTS`, the
  gateway rewrites each `Deliver` that has attachments, on both the live and the history
  path, edit entries included. It clears `attachments` and sets the body to `[image]` (or
  `[n images]`), followed by `" " + caption` when there is a caption. Deleted entries (no
  body) pass through unchanged.
- The link URL is a relative reference,
  `/v1/attachments/<uuid>?exp=<µs>&u=<user uuid>&sig=<base64url>`, resolved against the
  gateway's HTTP origin (the host serving `/v1/socket`). The SDK returns it as an absolute
  URL. The added `u` parameter names the user the link was issued to. The signature covers
  it, which is what lets the download stay bearer-free.

## 2. Gateway HTTP

The gateway gets two new routes on the same listener as `/v1/socket`. Both are mounted only
when `PUSH_ATTACHMENTS_ENABLED=true`.

- `POST /v1/attachments` takes `Authorization: Bearer <access token>`. The gateway checks
  the token exactly as it does for Identify. The body is streamed to message-svc in 64 KiB
  chunks over a client-streaming gRPC call (`push.internal.v1.Attachments/Upload`).
  - The gateway counts bytes as they pass. Past `PUSH_ATTACHMENT_MAX_BYTES` (default
    10 MiB) it stops reading and answers 413. A `Content-Length` above the limit is refused
    before any byte is read.
  - The answer is `201 {"attachment_id": "<uuid>", "expires_at": <µs>}`.
  - Error statuses map as follows: `RESOURCE_EXHAUSTED` becomes 429 with `Retry-After`;
    `INVALID_ARGUMENT` becomes 415 (bad type) or 422 (pixels, undecodable); `OUT_OF_RANGE`
    becomes 413; `UNAUTHENTICATED` becomes 401; `PERMISSION_DENIED` becomes 403; a
    `DEADLINE_EXCEEDED` (the upload's deadline passed) becomes 408 `timeout`;
    everything else becomes 503.
  - Every error body is JSON `{"error": "<code>", "message": "..."}`.
- `GET /v1/attachments/{id}?exp&u&sig` needs no token. message-svc
  (`Attachments/Download`, server-streaming) verifies the signature and expiry first; a
  failure is 403. A missing or deleted attachment, or a deleted message, is 404.
  - Response headers: `Content-Type` (the stored type), `Content-Length`,
    `Content-Disposition: inline`, `X-Content-Type-Options: nosniff`,
    `Content-Security-Policy: default-src 'none'; img-src 'self'`,
    `Cache-Control: private, max-age=<remaining link seconds>`,
    `Cross-Origin-Resource-Policy: same-site`.
  - The body has a total deadline: what is left of the link's lifetime, at least 60 s and
    at most 10 minutes. A body still streaming then is cut off.
- At most `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` (default 64) attachment requests,
  uploads and downloads together, are served at once; each holds its place until its
  response body has been sent. One more is answered 503 `unavailable` with
  `Retry-After: 1`.
- On shutdown the HTTP server stops accepting at once; requests still running get the same
  10 s drain as WebSockets and are then dropped, so a stalled response cannot hold the
  gateway up.

## 3. message-svc

### Processing (crate push-media, new)

push-media is a small crate with no I/O, which keeps the fuzzing surface isolated.

- It depends on `image = "=0.25.9"` (the last release with MSRV 1.85), with
  `default-features = false` and only the png, jpeg, gif and webp features.
- `sniff(bytes) -> Option<MediaType>` reads magic numbers only. Anything else is refused,
  SVG and HTML included, whatever Content-Type the client declared.
- `probe` reads the header dimensions without decoding pixels. It refuses more than
  `max_pixels` (default 40 MP) or a side over 16 384 px.
- The full decode then runs under `image::Limits` (max width and height, and an allocation
  cap). Animations are decoded frame by frame: at most 1 000 frames, and at most 400 MP of
  cumulative frame pixels. GIF frames are counted from their image descriptors before
  decoding, and a frame that is not inside the logical screen is refused.
- Metadata stripping is done by allowlist rewriting at the container level, so pixels and
  animation frames are kept byte-exact:
  - PNG keeps only the critical chunks plus `tRNS`, `PLTE`, `gAMA`, `cHRM`, `sRGB`, `iCCP`,
    `sBIT`, `pHYs`, `acTL`, `fcTL` and `fdAT`. It drops `eXIf`, `tEXt`, `zTXt`, `iTXt`,
    `tIME` and the rest.
  - JPEG drops `APP1` (EXIF/XMP), `APP13`, `COM` and every APPn except `APP0` (JFIF),
    `APP2` (ICC) and `APP14` (Adobe). A kept JFIF `APP0` is cut to its 16-byte header,
    without its embedded thumbnail.
  - GIF keeps the graphics control and NETSCAPE2.0/ANIMEXTS1.0 loop extensions and drops
    comment, plain text and other application extensions.
  - WebP keeps only the `VP8X`, `ICCP`, `ANIM`, `ANMF`, `ALPH`, `VP8 ` and `VP8L` chunks,
    so `EXIF`, `XMP ` and unknown chunks are dropped, and clears the VP8X EXIF and XMP flags.
    A RIFF size that does not match the file, or a file left without an image chunk, is refused.
- Orientation: when the EXIF orientation of a still image is not 1, the image is decoded,
  `apply_orientation` is applied, and the result is re-encoded in the same format (JPEG at
  quality 90, PNG, or lossless WebP). Animated images keep their frames, and orientation is
  ignored for them.
- Thumbnail: the first frame, oriented, is resized so that its longest side is at most
  160 px (triangle filter) and encoded as lossless WebP. If the result is over 8 KiB, the
  encoder walks down a quality ladder until it fits: palette quantisation to 256, 64, 16
  and then 4 colours (`color_quant`), then smaller sizes (120, 96, 64, 48 and 32 px). The
  4-colour 32 px output always fits.
- `sha256` is computed over the stored bytes.
- Fuzz targets live in `crates/push-media/fuzz` (cargo-fuzz): `sniff_probe` and `process`.
  A proptest/no-panic test runs the same code in the normal test suite.

### Storage

- Migration `0012_attachments.sql` creates `attachments` and `attachment_data` exactly as
  the request specifies. It adds `attachment_uploads (user_id uuid, at timestamptz,
  bytes bigint)` for the quotas, plus indexes on `(message_id)`, `(uploader_id)`,
  `(created_at) where claimed_at is null`, and `attachment_uploads (user_id, at)`.
- The `AttachmentStore` trait in push-domain has `put`, `get` (metadata), `data` (bytes),
  `delete`, `collect_garbage(now)` and `quota_usage(user, now)`. push-store implements it
  on Postgres, and `push_domain::memory` implements it for the tests.
- Transactional hooks on `Tx`:
  - `claim_attachments(ids, uploader, conversation, message, now) -> Result<Vec<Attachment>, ClaimError>`
    locks the rows `FOR UPDATE` and checks owner, unclaimed and `created_at > now - 24h`.
  - `attachments_of(&[MessageId])` returns metadata only.
  - `delete_message_attachments(message)` and `delete_user_attachments(user)` delete the
    rows.
- Lifecycle:
  - The claim runs inside `send_message`'s transaction.
  - Message deletion deletes the attachment rows in the delete transaction.
  - `user_deleted` deletes everything the user uploaded and their quota log.
  - A GC task in message-svc runs every 10 minutes under
    `pg_try_advisory_lock`, so only one replica works at a time. It deletes unclaimed uploads
    older than 24 h and quota rows older than 24 h.

### Quotas

The defaults are 60 uploads per rolling hour and 200 MiB of received bytes per rolling
24 h. They are configurable: `PUSH_ATTACHMENT_UPLOADS_PER_HOUR` and
`PUSH_ATTACHMENT_BYTES_PER_DAY`.

1. Before reading the image, a cheap pre-check refuses the upload if it is already over the
   count quota.
2. The final check runs in the insert transaction, under the per-user advisory lock (the
   existing `lock_users`).
3. A refusal carries `Retry-After`: the time until the oldest upload that counts toward the
   exceeded quota leaves its window.

Usage is kept in a separate log, so deleting messages does not reset a quota.

### Links

- The new application secret `attachment-link-key` is read from
  `PUSH_ATTACHMENT_LINK_KEY` or its `_FILE` variant. Under `PUSH_SECRET_OVERLAP` there is a
  `PUSH_ATTACHMENT_LINK_KEY_SECONDARY`.
- The signature is `HMAC-SHA256(key, "<uuid>|<exp µs>|<user uuid>")`, encoded as base64url
  without padding. The primary key signs; the primary and the secondary both verify, in
  constant time.
- Only message-svc holds the key: it issues links (`AttachmentLink`) and verifies them on
  download. The gateway never sees it.
- `AttachmentLink` checks four things: the message exists, the caller is allowed to see it
  (a member, and the seq is visible to them), it is not deleted, and the attachment belongs
  to it. Otherwise it answers `TARGET_NOT_FOUND`, or `NOT_MEMBER` for a conversation the
  caller cannot see.
- The TTL is `PUSH_ATTACHMENT_LINK_TTL_S` (default 300).
- Download re-checks that the attachment is claimed and that its message is not deleted.
- The key is reloadable: under `PUSH_SECRET_RELOAD=true` message-svc reads it through
  `SecretReloader::watch` / `ReloadableSecret::current()`. The chart mounts it with
  `secrets.reload` and `secrets.volume` through the whole-directory mount and the
  per-component key lists.

Service configuration:

- `PUSH_ATTACHMENTS_ENABLED`: default false in the binary; the chart sets it from
  `attachments.enabled`, whose default is true.
- `PUSH_ATTACHMENT_MAX_BYTES`, `PUSH_ATTACHMENT_MAX_PIXELS`,
  `PUSH_ATTACHMENT_UPLOADS_PER_HOUR`, `PUSH_ATTACHMENT_BYTES_PER_DAY` and
  `PUSH_ATTACHMENT_LINK_TTL_S`.
- Enabling attachments requires the link key.

## 4. Clients

### push-sdk

- Upload goes through the SDK's existing reqwest client, as an HTTP `POST` with the bearer
  token.
- `send_images(conversation, Vec<(Vec<u8>, String)>, caption)` writes one outbox row with
  the `client_msg_id`, plus an `outbox_attachments` row per image: its ordinal, media type,
  pending bytes, `upload_id` and `upload_expires_at`.
  - The outbox worker uploads each image that has no `upload_id`, with exponential
    backoff, and records the id. Once every image is uploaded, it sends with the same
    `client_msg_id` (the server deduplicates).
  - The pending bytes stay until the `SendAck`. If the Send is refused because an upload
    expired or is unknown, the worker clears that `upload_id` and uploads again.
  - After the ack, the bytes are deleted.
  - Result: a restart never re-uploads a finished upload and never sends twice.
- Events and history expose `attachments` as metadata plus the thumbnail. The local SQLite
  stores them in `message_attachments` and never stores full images.
- `attachment_link(message_id, attachment_id) -> {url, expires_at}` returns an absolute
  URL.
- `download_attachment(message_id, attachment_id) -> Vec<u8>` fetches a link and then the
  bytes. If the server answers 403, it renews the link once and retries.
- The SDK advertises `CAPABILITY_ATTACHMENTS` in Identify.

### Bindings

- The FFI JSON shapes are `sendImages`, `attachmentLink` and `downloadAttachment`, with
  base64 bytes in JSON.
- Node exposes `sendImages`, `attachmentLink` and `downloadAttachment` (Buffer). C exposes
  `push_client_send_images`, `push_client_attachment_link` and
  `push_client_download_attachment`.
- `docs/sdk-bindings.md` lists everything.

## 5. Agent bridge

### Inbound

1. An owner message with attachments is downloaded through `download_attachment`.
2. The bridge re-sniffs each image and refuses anything other than PNG, JPEG, WebP or GIF,
   or over the size limit.
3. It hands the images to the backend:
   - `Backend::accepts_images()`.
   - Coda: `session/prompt {text, images: [{mediaType, base64}]}`. This shape was checked
     against coda-cli's `coda-proto` `PromptParams`/`WireImage` and
     `docs/serve-protocol.md`. `session/steer` takes the same `images` field.
   - Other backends get the caption plus `(n image(s) not shown: this backend cannot take
     images)`.

### Outbound

- A new MCP tool, `send_image {path, caption?}` (served as `push.send_image`), takes a
  path.
- The path is canonicalized and must be inside the configured roots. The file is sniffed
  and must be within the size limit.
- The image goes to the owner's direct conversation through `send_images`.
- Coda does not return images in replies: its streaming events carry text, and its history
  carries image metadata only. The tool is therefore the only outbound path.

### Voice, masking and peek

- Voice transcripts show `(image)`, or `(n images)`, for messages with attachments.
- Chat-peek and logs show `[image]`/`[n images]`. They never show bytes, base64 or paths
  outside the roots.

## 6. Chart, docs, tests

### Chart

- An ingress path `/v1/attachments` (Prefix) routes to the gateway, with a body-size note.
  The example values set `nginx.ingress.kubernetes.io/proxy-body-size: 12m`.
- The secret key `attachment-link-key` is generated, or taken from
  `existingSecret`/`volume`, with `attachment-link-key-secondary` under overlap. It is
  mounted or injected into message-svc only.
- New values: `attachments.enabled`, `attachments.maxBytes`, `attachments.maxPixels`,
  `attachments.uploadsPerHour`, `attachments.bytesPerDay` and
  `attachments.linkTtlSeconds`.

### Docs

- New: `docs/attachments.md`.
- Updated: `docs/sdk-bindings.md`, `docs/agent-bridge.md`,
  `docs/deployment-configuration.md` (values, secret, ingress body size, DB growth and how
  to watch it) and `docs/deployment-upgrade.md`.
- The CHANGELOG release note warns `existingSecret` users that they must add
  `attachment-link-key`.

### Tests

- Unit tests:
  - push-media: sniffing, limits, stripping (a GPS EXIF JPEG), orientation, thumbnail size
    and format, and animation frames.
  - Domain scenarios: claim and refusals, the message, user and GC deletes.
- Store contract tests run on both memory and Postgres.
- message-svc gRPC tests: link signing with primary and secondary keys, expiry, a
  non-member, a deleted message, and quotas.
- Gateway HTTP tests: 201, 413, 429, 403 and 404, and the headers.
- Old-client fallback test.
- SDK: outbox idempotency across a restart between upload and send, and history with
  attachments. Node and C binding tests.
- Bridge:
  - a fake-backend image arrives as image content;
  - `send_image` refuses paths outside the roots and disallowed types;
  - masking.
- push-smoke: an `images` scenario with two SDK clients (upload, send, check the thumbnail,
  download, compare sha256). It runs in-process in the rust job, and in the chart's helm
  test against minikube (`deploy/minikube/up.ps1 -Smoke`).
- CI: a `media-fuzz` job alongside `voice-adapter-fuzz`.

## 7. Delivery

There are four sequential PRs, each green on its own:

1. Protocol, push-media, store, message-svc and gateway (service-level default: off).
2. push-sdk, bindings and the push-smoke images scenario.
3. push-bridge.
4. Chart, secret (rotation-aware), docs and the minikube smoke.
