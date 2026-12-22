//! The keys of a copy. The data key of an attachment is wrapped again for the trail: by the
//! trail key, or, with `erasure: cryptoShred`, by the data key of the account that sent it, so
//! that destroying that key makes the copied bytes unreadable too.

use std::sync::Arc;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use async_trait::async_trait;
use push_blob::keys::{Dek, KeyWrapper, WrappedKey};
use push_domain::{DomainError, DomainResult};
use rand::TryRngCore;
use zeroize::Zeroizing;

use super::{CopyError, CopyRow};
use crate::erasure::{DataKeys, KeyError, KeyId, KeyState, Month};

/// The algorithm of a key wrapped by an account's data key.
const DATA_KEY: &str = "A256GCM";

const NONCE_BYTES: usize = 12;

/// Why the data key of a copy cannot be had.
#[derive(Debug, PartialEq, Eq)]
pub enum Unwrapped {
    /// The account's data key was destroyed, or never stored: the bytes are gone for good.
    Gone(String),
    Failed(String),
}

/// Wraps and unwraps the data keys of copies.
#[derive(Clone)]
pub struct CopyKeys {
    trail: Arc<dyn KeyWrapper>,
    data: Option<Arc<dyn DataKeys>>,
}

impl CopyKeys {
    pub fn new(trail: Arc<dyn KeyWrapper>, data: Option<Arc<dyn DataKeys>>) -> CopyKeys {
        CopyKeys { trail, data }
    }

    /// The key of `row` wrapped for the trail, or for the account that sent the attachment.
    pub async fn wrap(&self, dek: &Dek, row: &CopyRow) -> Result<WrappedKey, CopyError> {
        let Some(data) = &self.data else {
            return Ok(self.trail.wrap(dek).await?);
        };
        let month = Month::of(row.day);
        let (id, key) = data.key_for(row.subject, month, row.queued_at).await?;
        let key_id = id.to_string();
        let mut nonce = [0u8; NONCE_BYTES];
        rand::rngs::OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| KeyError::Wrap)?;
        let payload = Payload {
            msg: dek.as_slice(),
            aad: key_id.as_bytes(),
        };
        let sealed = Aes256Gcm::new(key.as_slice().into())
            .encrypt(Nonce::from_slice(&nonce), payload)
            .map_err(|_| KeyError::Wrap)?;
        Ok(WrappedKey {
            key_id,
            algorithm: DATA_KEY.into(),
            ciphertext: [nonce.as_slice(), &sealed].concat(),
        })
    }

    /// The data key that `wrapped` holds.
    pub async fn open(&self, wrapped: &WrappedKey) -> Result<Dek, Unwrapped> {
        match (wrapped.key_id.parse::<KeyId>(), &self.data) {
            (Ok(id), Some(data)) => self.open_with(data.as_ref(), &id, wrapped).await,
            (Ok(_), None) => Err(Unwrapped::Failed("no data keys are kept".into())),
            (Err(_), _) => match self.trail.unwrap(wrapped).await {
                Ok(dek) => Ok(dek),
                Err(error) => Err(Unwrapped::Failed(error.to_string())),
            },
        }
    }

    async fn open_with(
        &self,
        data: &dyn DataKeys,
        id: &KeyId,
        wrapped: &WrappedKey,
    ) -> Result<Dek, Unwrapped> {
        let failed = |reason: &str| Unwrapped::Failed(reason.to_string());
        let key = match data
            .find(id)
            .await
            .map_err(|error| failed(&error.to_string()))?
        {
            KeyState::Live(key) => key,
            KeyState::Destroyed { reason, .. } => return Err(Unwrapped::Gone(reason)),
            KeyState::Missing => return Err(Unwrapped::Gone("key_missing".into())),
        };
        let (nonce, sealed) = wrapped
            .ciphertext
            .split_at_checked(NONCE_BYTES)
            .ok_or_else(|| failed("a wrapped key is too short"))?;
        let payload = Payload {
            msg: sealed,
            aad: wrapped.key_id.as_bytes(),
        };
        let plain = Aes256Gcm::new(key.as_slice().into())
            .decrypt(Nonce::from_slice(nonce), payload)
            .map(Zeroizing::new)
            .map_err(|_| failed("a wrapped key does not open"))?;
        let dek: [u8; 32] = plain
            .as_slice()
            .try_into()
            .map_err(|_| failed("a data key has 32 bytes"))?;
        Ok(Zeroizing::new(dek))
    }
}

/// A key wrapper that only returns one key, for the decryption of a single copy.
pub struct FixedKey(pub Dek);

#[async_trait]
impl KeyWrapper for FixedKey {
    async fn wrap(&self, _: &Dek) -> DomainResult<WrappedKey> {
        Err(DomainError::Store("a fixed key does not wrap".into()))
    }

    async fn unwrap(&self, _: &WrappedKey) -> DomainResult<Dek> {
        Ok(self.0.clone())
    }
}

/// The attachment key, which push-audit may only use to unwrap.
pub struct UnwrapOnly(pub Arc<dyn KeyWrapper>);

#[async_trait]
impl KeyWrapper for UnwrapOnly {
    async fn wrap(&self, _: &Dek) -> DomainResult<WrappedKey> {
        Err(DomainError::Store(
            "the attachment key is used to unwrap only".into(),
        ))
    }

    async fn unwrap(&self, key: &WrappedKey) -> DomainResult<Dek> {
        self.0.unwrap(key).await
    }
}

#[cfg(test)]
mod tests;
