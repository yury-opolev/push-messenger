# Attachment Blob Store Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans. Track acceptance evidence in session SQL.

**Goal:** Deliver REQUEST PUSH images with streaming private byte storage, envelope encryption and reliable lifecycle operations.

**Architecture:** Keep metadata authorization and transactions in push-domain/push-store. Isolate byte providers and key providers behind streaming interfaces; publish before metadata and delete through a transactional outbox.

**Tech Stack:** Rust, object_store, RustCrypto AES-GCM, zeroize, sqlx/PostgreSQL, tonic, Helm.

---

### Task 1: Streaming byte contract and object providers

- [x] Define `crates\push-domain\src\blob.rs`: ByteStream, BlobRead, BlobPage and BlobStore.
- [x] Add bounded no-overwrite memory and local/object_store providers in `crates\push-blob`.
- [x] Add shared contracts covering failed/aborted creation, ranges, list pagination and deletion.
- [x] Run `cargo test -p push-blob` and review contract compliance before integration.

### Task 2: Encryption and key wrapping

- [x] Add `crates\push-blob\src\encryption.rs` for authenticated segmented streaming.
- [x] Add separate key-wrapper modules for local, Azure, AWS and GCP, with redacted errors.
- [x] Test boundaries, tampering, partial reads, checked offsets and key rotation with fakes.
- [x] Run `cargo test -p push-blob` and review cryptographic invariants.

### Task 3: Persistence and service integration

- [x] Separate metadata from bytes in `crates\push-domain\src\attachments.rs`.
- [x] Add forward-only schema migration in `crates\push-store\migrations` for envelopes,
  explicit location/format and deletion outbox; never edit migration 0012.
- [x] Implement bounded PostgreSQL byte streams and metadata/envelope quota transactions.
- [x] Stream signed member and owner downloads in `crates\push-message-svc\src\attachments.rs`.
- [x] Test unchanged quotas/claims/auth, deletion races, GC and multi-replica outbox retries.
- [x] Run `cargo test -p push-domain -p push-message-svc -p push-store`.

### Task 4: Online operations and configuration

- [x] Add explicit validated store/key configuration and bounded wrapper policies.
- [x] Implement migrate/encrypt and rewrap commands using verified copy and compare-and-swap.
- [x] Add interruption/idempotency and fallback tests.
- [x] Add opt-in Helm settings without altering default manifests.
- [x] Update `docs\attachments.md` for identities, egress, storage sizing, migration, rotation,
  purge/backup threat model and cloud-only acceptance.

### Task 5: Delivery

- [x] Add local/MinIO smoke CI and run all available targeted validation.
- [x] Perform independent spec and quality review; fix findings.
- [ ] Push branch and open PR referencing REQUEST PUSH images.
- [ ] Merge only after all checks pass and requirements are accounted for.
- [ ] Pull main and remove only this request's worktree.

Validation before PR: full workspace 3330 passed before final SDK upgrades;
final provider suite 35 passed, one opt-in MinIO test ignored; genuine Rust 1.91.1
workspace build, formatting, strict Clippy and dependency policies passed.
Helm matrix: 280 checks; real MinIO contract and encrypted local/MinIO smoke passed.
The latest PostgreSQL rerun is blocked by the local Docker engine being unavailable;
final hosted CI remains required. Private Azure and deployed minikube acceptance
have not run and must not be represented as passing.
