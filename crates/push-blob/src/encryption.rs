//! Versioned, independently authenticated segments; not Azure SDK wire-format interoperability.

use std::{ops::Range, sync::Arc};

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use futures_util::{StreamExt, stream};
use hkdf::Hkdf;
use push_domain::{AttachmentId, BlobRead, BlobStore, ByteStream, DomainError, DomainResult};
use rand::TryRngCore;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::keys::{Dek, Envelope, KeyWrapper};

const HEADER_BYTES: u64 = 24;
const TAG_BYTES: u64 = 16;
const MAGIC: &[u8; 8] = b"PUSHBLB\0";
const VERSION: u32 = 1;
const CIPHER: &str = "HKDF-SHA256-AES-256-GCM-STREAM";
const SEGMENT_KEY_LABEL: &[u8] = b"push-messenger/attachment-segment-key\0";
/// Keeps attacker-controlled envelopes from allocating arbitrary amounts of memory.
pub const MAX_SEGMENT_BYTES: u32 = 16 * 1024 * 1024;
pub const DEFAULT_SEGMENT_BYTES: u32 = 4 * 1024 * 1024;

fn invalid() -> DomainError {
    DomainError::Store("attachment ciphertext authentication failed".into())
}

fn header(segment: u32, length: u64) -> [u8; 24] {
    let mut bytes = [0; 24];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..12].copy_from_slice(&VERSION.to_le_bytes());
    bytes[12..16].copy_from_slice(&segment.to_le_bytes());
    bytes[16..].copy_from_slice(&length.to_le_bytes());
    bytes
}

fn segments(length: u64, segment: u32) -> u64 {
    (length / u64::from(segment) + u64::from(!length.is_multiple_of(u64::from(segment)))).max(1)
}

fn ciphertext_size(length: u64, segment: u32) -> DomainResult<u64> {
    length
        .checked_add(
            segments(length, segment)
                .checked_mul(TAG_BYTES)
                .ok_or_else(invalid)?,
        )
        .and_then(|n| n.checked_add(HEADER_BYTES))
        .ok_or_else(invalid)
}

fn segment_key(dek: &Dek, id: AttachmentId, index: u64, final_segment: bool) -> DomainResult<Dek> {
    let mut info = Vec::with_capacity(SEGMENT_KEY_LABEL.len() + 29);
    info.extend_from_slice(SEGMENT_KEY_LABEL);
    info.extend_from_slice(&VERSION.to_le_bytes());
    info.extend_from_slice(id.0.as_bytes());
    info.extend_from_slice(&index.to_be_bytes());
    info.push(u8::from(final_segment));
    let mut key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(None, dek.as_slice())
        .expand(&info, key.as_mut())
        .map_err(|_| invalid())?;
    Ok(key)
}

fn aad(header: &[u8; 24], id: AttachmentId, index: u64, final_segment: bool) -> Vec<u8> {
    let mut aad = Vec::with_capacity(49);
    aad.extend_from_slice(header);
    aad.extend_from_slice(id.0.as_bytes());
    aad.extend_from_slice(&index.to_be_bytes());
    aad.push(u8::from(final_segment));
    aad
}

struct Reader {
    body: ByteStream,
    pending: bytes::Bytes,
}

impl Reader {
    fn new(body: ByteStream) -> Self {
        Self {
            body,
            pending: bytes::Bytes::new(),
        }
    }

    async fn exact(&mut self, length: usize) -> DomainResult<Zeroizing<Vec<u8>>> {
        let mut result = Zeroizing::new(Vec::with_capacity(length));
        while result.len() < length {
            if self.pending.is_empty() {
                self.pending = self.body.next().await.ok_or_else(invalid)??;
                if self.pending.is_empty() {
                    continue;
                }
            }
            let count = (length - result.len()).min(self.pending.len());
            result.extend_from_slice(&self.pending.split_to(count));
        }
        Ok(result)
    }

    async fn end(&mut self) -> DomainResult<()> {
        if !self.pending.is_empty() {
            return Err(invalid());
        }
        while let Some(part) = self.body.next().await {
            if !part?.is_empty() {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

/// Plaintext-facing wrapper. Envelopes must be committed with attachment metadata by the caller.
/// A failed metadata commit leaves only an age-gated ciphertext orphan.
pub struct EncryptedBlobStore {
    inner: Arc<dyn BlobStore>,
    keys: Arc<dyn KeyWrapper>,
    segment: u32,
}

impl EncryptedBlobStore {
    pub fn new(
        inner: Arc<dyn BlobStore>,
        keys: Arc<dyn KeyWrapper>,
        segment: u32,
    ) -> DomainResult<Self> {
        if segment == 0 || segment > MAX_SEGMENT_BYTES {
            return Err(invalid());
        }
        Ok(Self {
            inner,
            keys,
            segment,
        })
    }

    pub async fn put(
        &self,
        id: AttachmentId,
        body: ByteStream,
        plaintext_bytes: u64,
        max_bytes: u64,
    ) -> DomainResult<Envelope> {
        self.put_at(id, id, body, plaintext_bytes, max_bytes).await
    }

    /// A new physical generation allows verified online migration without replacing live bytes.
    pub async fn put_at(
        &self,
        id: AttachmentId,
        object_id: AttachmentId,
        body: ByteStream,
        plaintext_bytes: u64,
        max_bytes: u64,
    ) -> DomainResult<Envelope> {
        if plaintext_bytes > max_bytes {
            return Err(invalid());
        }
        let mut dek: Dek = Zeroizing::new([0; 32]);
        rand::rngs::OsRng
            .try_fill_bytes(dek.as_mut())
            .map_err(|_| invalid())?;
        let key = self.keys.wrap(&dek).await?;
        let envelope = Envelope {
            format_version: VERSION,
            cipher: CIPHER.into(),
            segment_bytes: self.segment,
            plaintext_bytes,
            key,
        };
        let header = header(self.segment, plaintext_bytes);
        let state = EncryptState {
            reader: Reader::new(body),
            dek,
            header,
            id,
            index: 0,
            remaining: plaintext_bytes,
            segment: self.segment,
            done: false,
            emitted_header: false,
        };
        let encrypted = stream::try_unfold(state, |mut state| async move {
            if !state.emitted_header {
                state.emitted_header = true;
                return Ok(Some((bytes::Bytes::copy_from_slice(&state.header), state)));
            }
            if state.done {
                return Ok(None);
            }
            let count = state.remaining.min(u64::from(state.segment)) as usize;
            let plain = state.reader.exact(count).await?;
            state.remaining -= count as u64;
            let final_segment = state.remaining == 0;
            if final_segment {
                state.reader.end().await?;
            }
            let key = segment_key(&state.dek, state.id, state.index, final_segment)?;
            let cipher = Aes256Gcm::new_from_slice(key.as_slice()).map_err(|_| invalid())?;
            let encrypted = cipher
                .encrypt(
                    Nonce::from_slice(&[0; 12]),
                    Payload {
                        msg: &plain,
                        aad: &aad(&state.header, state.id, state.index, final_segment),
                    },
                )
                .map_err(|_| invalid())?;
            state.index = state.index.checked_add(1).ok_or_else(invalid)?;
            state.done = final_segment;
            Ok(Some((bytes::Bytes::from(encrypted), state)))
        });
        let expected = ciphertext_size(plaintext_bytes, self.segment)?;
        let written = self
            .inner
            .put(object_id, Box::pin(encrypted), expected)
            .await?;
        if written != expected {
            return Err(invalid());
        }
        Ok(envelope)
    }

    pub async fn get(
        &self,
        id: AttachmentId,
        envelope: &Envelope,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        self.get_at(id, id, envelope, range).await
    }

    pub async fn get_at(
        &self,
        id: AttachmentId,
        object_id: AttachmentId,
        envelope: &Envelope,
        range: Option<Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        if envelope.format_version != VERSION
            || envelope.cipher != CIPHER
            || envelope.segment_bytes == 0
            || envelope.segment_bytes > MAX_SEGMENT_BYTES
        {
            return Err(invalid());
        }
        let expected = ciphertext_size(envelope.plaintext_bytes, envelope.segment_bytes)?;
        let Some(head) = self.inner.get(object_id, Some(0..HEADER_BYTES)).await? else {
            return Ok(None);
        };
        if head.total_size != expected || head.size != HEADER_BYTES {
            return Err(invalid());
        }
        let expected_header = header(envelope.segment_bytes, envelope.plaintext_bytes);
        let mut reader = Reader::new(head.body);
        let actual = reader.exact(HEADER_BYTES as usize).await?;
        reader.end().await?;
        if actual.as_slice() != expected_header {
            return Err(invalid());
        }
        let selected = range.unwrap_or(0..envelope.plaintext_bytes);
        if selected.start > selected.end || selected.end > envelope.plaintext_bytes {
            return Err(invalid());
        }
        let segment = u64::from(envelope.segment_bytes);
        // Even an empty range authenticates the header through a real segment.
        let first = (selected.start / segment)
            .min(segments(envelope.plaintext_bytes, envelope.segment_bytes) - 1);
        let last = if selected.is_empty() {
            first
        } else {
            (selected.end - 1) / segment
        };
        let stride = segment.checked_add(TAG_BYTES).ok_or_else(invalid)?;
        let offset = first
            .checked_mul(stride)
            .and_then(|n| n.checked_add(HEADER_BYTES))
            .ok_or_else(invalid)?;
        let end = if last == segments(envelope.plaintext_bytes, envelope.segment_bytes) - 1 {
            expected
        } else {
            last.checked_add(1)
                .and_then(|n| n.checked_mul(stride))
                .and_then(|n| n.checked_add(HEADER_BYTES))
                .ok_or_else(invalid)?
        };
        let Some(read) = self.inner.get(object_id, Some(offset..end)).await? else {
            return Err(invalid());
        };
        if read.total_size != expected || read.size != end - offset {
            return Err(invalid());
        }
        let dek = self.keys.unwrap(&envelope.key).await?;
        let state = DecryptState {
            reader: Reader::new(read.body),
            dek,
            header: expected_header,
            id,
            index: first,
            last,
            segment: envelope.segment_bytes,
            length: envelope.plaintext_bytes,
            selected: selected.clone(),
            done: false,
        };
        let body = stream::try_unfold(state, |mut state| async move {
            if state.done {
                return Ok(None);
            }
            let position = state
                .index
                .checked_mul(u64::from(state.segment))
                .ok_or_else(invalid)?;
            let count = (state.length - position).min(u64::from(state.segment));
            let bytes = state.reader.exact((count + TAG_BYTES) as usize).await?;
            let final_segment = position + count == state.length;
            let key = segment_key(&state.dek, state.id, state.index, final_segment)?;
            let cipher = Aes256Gcm::new_from_slice(key.as_slice()).map_err(|_| invalid())?;
            let plain = Zeroizing::new(
                cipher
                    .decrypt(
                        Nonce::from_slice(&[0; 12]),
                        Payload {
                            msg: &bytes,
                            aad: &aad(&state.header, state.id, state.index, final_segment),
                        },
                    )
                    .map_err(|_| invalid())?,
            );
            let start = state.selected.start.saturating_sub(position).min(count) as usize;
            let end = state.selected.end.saturating_sub(position).min(count) as usize;
            let output = bytes::Bytes::copy_from_slice(&plain[start..end]);
            state.done = state.index == state.last;
            if state.done {
                state.reader.end().await?;
            }
            state.index = state.index.checked_add(1).ok_or_else(invalid)?;
            Ok(Some((output, state)))
        });
        Ok(Some(BlobRead {
            body: Box::pin(body),
            size: selected.end - selected.start,
            total_size: envelope.plaintext_bytes,
        }))
    }
}

struct EncryptState {
    reader: Reader,
    dek: Dek,
    header: [u8; 24],
    id: AttachmentId,
    index: u64,
    remaining: u64,
    segment: u32,
    done: bool,
    emitted_header: bool,
}

struct DecryptState {
    reader: Reader,
    dek: Dek,
    header: [u8; 24],
    id: AttachmentId,
    index: u64,
    last: u64,
    segment: u32,
    length: u64,
    selected: Range<u64>,
    done: bool,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use futures_util::{StreamExt, stream};
    use push_domain::{AttachmentId, BlobStore, ByteStream};

    use super::*;
    use crate::keys::LocalKeyWrapper;
    use crate::memory::MemoryBlobStore;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn hkdf_and_segment_format_known_answers_and_domain_separation() {
        let seed = Zeroizing::new(std::array::from_fn(|i| i as u8));
        let id = AttachmentId(uuid::Uuid::nil());
        let key = segment_key(&seed, id, 0, true).unwrap();
        // Independently computed with Python hmac/hashlib and cryptography AESGCM.
        assert_eq!(
            hex(key.as_slice()),
            "e6b9a8ea6b5d96ddeb170a48b89c2a82ca14867e3df05759a9844de88682a6e1"
        );
        let head = header(32, 3);
        let cipher = Aes256Gcm::new_from_slice(key.as_slice()).unwrap();
        let encrypted = cipher
            .encrypt(
                Nonce::from_slice(&[0; 12]),
                Payload {
                    msg: b"abc",
                    aad: &aad(&head, id, 0, true),
                },
            )
            .unwrap();
        let mut encoded = head.to_vec();
        encoded.extend_from_slice(&encrypted);
        assert_eq!(
            hex(&encoded),
            "50555348424c4200010000002000000003000000000000008927718ec5c628e56c507f429e9755092b2fe6"
        );
        let different_seed = Zeroizing::new([1; 32]);
        let mut keys = std::collections::HashSet::new();
        for seed in [&seed, &different_seed] {
            for id in [id, AttachmentId(uuid::Uuid::from_u128(1))] {
                for index in 0..10 {
                    for finality in [false, true] {
                        assert!(
                            keys.insert(segment_key(seed, id, index, finality).unwrap().to_vec())
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn overhead_is_checked_separately_from_plaintext_limit() {
        assert_eq!(ciphertext_size(0, 32).unwrap(), 40);
        assert_eq!(ciphertext_size(32, 32).unwrap(), 72);
        assert_eq!(ciphertext_size(33, 32).unwrap(), 89);
        assert!(ciphertext_size(u64::MAX, 1).is_err());
    }

    fn body(data: Vec<u8>) -> ByteStream {
        Box::pin(stream::iter(
            data.chunks(7)
                .map(|p| Ok(p.to_vec().into()))
                .collect::<Vec<_>>(),
        ))
    }

    async fn collect(mut read: push_domain::BlobRead) -> push_domain::DomainResult<Vec<u8>> {
        let mut bytes = Vec::new();
        while let Some(part) = read.body.next().await {
            bytes.extend_from_slice(&part?);
        }
        Ok(bytes)
    }

    #[tokio::test]
    async fn boundaries_ranges_and_ciphertext_are_not_plaintext() {
        let raw = Arc::new(MemoryBlobStore::default());
        let store = EncryptedBlobStore::new(
            raw.clone(),
            Arc::new(LocalKeyWrapper::from_keys([5; 32], None)),
            32,
        )
        .unwrap();
        for size in [0_usize, 1, 31, 32, 33, 1000] {
            let id = AttachmentId::new();
            let plain: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let envelope = store
                .put(id, body(plain.clone()), size as u64, size as u64)
                .await
                .unwrap();
            let encrypted = collect(raw.get(id, None).await.unwrap().unwrap())
                .await
                .unwrap();
            assert_ne!(plain, encrypted);
            assert_eq!(
                collect(store.get(id, &envelope, None).await.unwrap().unwrap())
                    .await
                    .unwrap(),
                plain
            );
            for range in [
                0..size.min(1),
                size / 2..size.min(size / 2 + 3),
                size.saturating_sub(1)..size,
            ] {
                assert_eq!(
                    collect(
                        store
                            .get(id, &envelope, Some(range.start as u64..range.end as u64))
                            .await
                            .unwrap()
                            .unwrap()
                    )
                    .await
                    .unwrap(),
                    plain[range]
                );
            }
            assert!(
                store
                    .get(id, &envelope, Some(size as u64..size as u64 + 1))
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn corruption_identity_order_truncation_and_extension_fail_closed() {
        let raw = Arc::new(MemoryBlobStore::default());
        let store = EncryptedBlobStore::new(
            raw.clone(),
            Arc::new(LocalKeyWrapper::from_keys([5; 32], None)),
            32,
        )
        .unwrap();
        let id = AttachmentId::new();
        let envelope = store.put(id, body(vec![6; 100]), 100, 100).await.unwrap();
        let original = collect(raw.get(id, None).await.unwrap().unwrap())
            .await
            .unwrap();
        let mut variants = Vec::new();
        for offset in [0, 8, 12, 16, 24, 60, original.len() - 1] {
            let mut changed = original.clone();
            changed[offset] ^= 1;
            variants.push(changed);
        }
        let mut swapped = original.clone();
        swapped[24..72].copy_from_slice(&original[72..120]);
        swapped[72..120].copy_from_slice(&original[24..72]);
        variants.push(swapped);
        variants.push(original[..original.len() - 1].to_vec());
        let mut extended = original.clone();
        extended.push(0);
        variants.push(extended);
        for changed in variants {
            raw.delete(id).await.unwrap();
            raw.put(id, body(changed.clone()), changed.len() as u64)
                .await
                .unwrap();
            match store.get(id, &envelope, None).await {
                Err(_) => {}
                Ok(Some(read)) => assert!(collect(read).await.is_err()),
                Ok(None) => panic!("missing object"),
            }
        }
        let other = AttachmentId::new();
        raw.put(other, body(original.clone()), original.len() as u64)
            .await
            .unwrap();
        assert!(
            collect(store.get(other, &envelope, None).await.unwrap().unwrap())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn incorrect_declared_length_and_limit_leave_nothing_readable() {
        let raw = Arc::new(MemoryBlobStore::default());
        let store = EncryptedBlobStore::new(
            raw.clone(),
            Arc::new(LocalKeyWrapper::from_keys([5; 32], None)),
            32,
        )
        .unwrap();
        for (size, limit) in [(1, 0), (0, 10), (2, 10)] {
            let id = AttachmentId::new();
            assert!(store.put(id, body(vec![1]), size, limit).await.is_err());
            assert!(raw.get(id, None).await.unwrap().is_none());
        }
    }
}
