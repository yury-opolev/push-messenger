# REQUEST PUSH images: byte storage and envelope encryption

The accepted request is implemented without changing the client or internal wire protocol.
PostgreSQL metadata, claims, thumbnails, quotas and signed-link authorization remain authoritative.

## Boundaries and alternatives

Use a media-independent streaming BlobStore in push-domain and maintained object_store
adapters for local, Azure, S3 and GCS. Keeping bytea inside AttachmentStore would preserve
the coupling and cannot support large files; direct presigned client uploads would change
the authorization model. Neither alternative meets the accepted request.

Image processing retains its bounded input/output buffers. Storage and download pipelines
use bounded chunks; PostgreSQL reads use substring queries rather than loading whole bytea.
Creation must refuse replacement and publish only completed objects.

## Encryption

An application-layer wrapper uses RustCrypto AES-256-GCM, with an independent zeroized
random 32-byte DEK seed per attachment. HKDF-SHA256 derives a single-use AES key for each
segment, binding a fixed label, format version, UUID, segment index and finality; every
segment uses the constant zero nonce. The seed is never a cipher key. Local KEKs use
RFC3394 AES-KW, not GCM. Azure RSA-OAEP-256 keys require at least 4096 bits and wrapKey/
unwrapKey operations, validated through authenticated key-properties reads at startup
and on new versions. This requires key read permission as well as wrap/unwrap: a strict
wrap/unwrap-only identity cannot satisfy the revised inspection requirement.
A versioned header, UUID, segment position and finality
are authenticated. Checked arithmetic maps plaintext ranges to ciphertext segments.
Envelope records live with metadata, never with objects. Local keys and identity-authenticated
Azure Key Vault, AWS KMS and GCP KMS wrap keys, recording an immutable KEK version.
Key operations are bounded by deadlines, retries and replica concurrency limits.
There is no DEK cache initially: every read checks metadata and unwraps once.

## Consistency and operations

Publish bytes before committing metadata and its envelope in the quota transaction.
Metadata deletion transactionally enqueues external byte deletion. Workers use database
leases/locks, bounded batches and retry backoff. An age-gated sweep removes unpublished
orphans. Metadata authorization always precedes object reads.

Migration uses explicit per-attachment format/location state and compare-and-swap updates,
verifies plaintext length and SHA-256 before switching, and removes source bytes only after
the switch commits. Rewrap updates only envelope records with compare-and-swap. Both resume
after interruption and tolerate concurrent deletion.

Deleting live envelopes prevents new authorized reads, but cannot erase DEKs in prior
database backups, provider snapshots or an already-running download. No backup-erasure
claim is made. Thumbnails, text and captions remain plaintext intentionally.

## Compatibility, validation and external acceptance

No key provider preserves the existing PostgreSQL plaintext default. Configured encryption
never downgrades on failures. Object storage requires a key provider unless explicitly
allowed unencrypted for development. Legacy reads require explicit configuration when
encryption is enabled. Default Helm rendering must be unchanged.

Focused contract, tampering/range, fake-provider, ordering and migration tests precede
workspace checks. Local/MinIO smoke CI exercises signed downloads. Private Azure endpoints,
real cloud identities and cloud KEK rotation require separately authorized external acceptance;
fakes are not evidence of those deployments.
