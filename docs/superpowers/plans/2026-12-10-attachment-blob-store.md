# Attachment Blob Store Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans. Track acceptance evidence in session SQL.

**Goal:** Deliver REQUEST PUSH images with streaming private byte storage, envelope encryption and reliable lifecycle operations.

**Architecture:** Keep metadata authorization and transactions in push-domain/push-store. Isolate byte providers and key providers behind streaming interfaces; publish before metadata and delete through a transactional outbox.

**Tech Stack:** Rust, object_store, RustCrypto AES-GCM, zeroize, sqlx/PostgreSQL, tonic, Helm.

---

### Task 1: Streaming byte contract and object providers

- [ ] Define `crates\push-domain\src\blob.rs`: ByteStream, BlobRead, BlobPage and BlobStore.
- [ ] Add bounded no-overwrite memory and local/object_store providers in `crates\push-blob`.
- [ ] Add shared contracts covering failed/aborted creation, ranges, list pagination and deletion.
- [ ] Run `cargo test -p push-blob` and review contract compliance before integration.

### Task 2: Encryption and key wrapping

- [ ] Add `crates\push-blob\src\encryption.rs` for authenticated segmented streaming.
- [ ] Add separate key-wrapper modules for local, Azure, AWS and GCP, with redacted errors.
- [ ] Test boundaries, tampering, partial reads, checked offsets and key rotation with fakes.
- [ ] Run `cargo test -p push-blob` and review cryptographic invariants.

### Task 3: Persistence and service integration

- [ ] Separate metadata from bytes in `crates\push-domain\src\attachments.rs`.
- [ ] Add forward-only schema migration in `crates\push-store\migrations` for envelopes,
  explicit location/format and deletion outbox; never edit migration 0012.
- [ ] Implement bounded PostgreSQL byte streams and metadata/envelope quota transactions.
- [ ] Stream signed member and owner downloads in `crates\push-message-svc\src\attachments.rs`.
- [ ] Test unchanged quotas/claims/auth, deletion races, GC and multi-replica outbox retries.
- [ ] Run `cargo test -p push-domain -p push-message-svc -p push-store`.

### Task 4: Online operations and configuration

- [ ] Add explicit validated store/key configuration and bounded wrapper policies.
- [ ] Implement migrate/encrypt and rewrap commands using verified copy and compare-and-swap.
- [ ] Add interruption/idempotency and fallback tests.
- [ ] Add opt-in Helm settings without altering default manifests.
- [ ] Update `docs\attachments.md` for identities, egress, storage sizing, migration, rotation,
  purge/backup threat model and cloud-only acceptance.

### Task 5: Delivery

- [ ] Add local/MinIO smoke CI and run all available targeted validation.
- [ ] Perform independent spec and quality review; fix findings.
- [ ] Push branch and open PR referencing REQUEST PUSH images.
- [ ] Merge only after all checks pass and requirements are accounted for.
- [ ] Pull main and remove only this request's worktree.
