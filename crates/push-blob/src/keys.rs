//! Key wrapping is independent of byte storage. Errors contain classes, never provider bodies.

use async_trait::async_trait;
use push_domain::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub type Dek = Zeroizing<[u8; 32]>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedKey {
    pub key_id: String,
    pub algorithm: String,
    pub ciphertext: Vec<u8>,
}

impl std::fmt::Debug for WrappedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WrappedKey").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub format_version: u32,
    pub cipher: String,
    pub segment_bytes: u32,
    pub plaintext_bytes: u64,
    pub key: WrappedKey,
}

#[async_trait]
pub trait KeyWrapper: Send + Sync {
    async fn wrap(&self, dek: &Dek) -> push_domain::DomainResult<WrappedKey>;
    async fn unwrap(&self, key: &WrappedKey) -> push_domain::DomainResult<Dek>;
}

pub(crate) fn key_error() -> DomainError {
    DomainError::Store("attachment key operation failed".into())
}

/// File keys are deliberately not reloadable: retain the old file as secondary during rotation.
pub struct LocalKeyWrapper {
    primary: Dek,
    secondary: Option<Dek>,
}

impl LocalKeyWrapper {
    pub fn from_keys(primary: [u8; 32], secondary: Option<[u8; 32]>) -> Self {
        Self {
            primary: Zeroizing::new(primary),
            secondary: secondary.map(Zeroizing::new),
        }
    }

    pub fn from_files(
        primary: &std::path::Path,
        secondary: Option<&std::path::Path>,
    ) -> DomainResult<Self> {
        fn read(path: &std::path::Path) -> DomainResult<Dek> {
            use std::io::Read;
            let mut bytes = Zeroizing::new(Vec::new());
            std::fs::File::open(path)
                .map_err(|_| key_error())?
                .take(33)
                .read_to_end(&mut bytes)
                .map_err(|_| key_error())?;
            let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| key_error())?;
            Ok(Zeroizing::new(key))
        }
        Ok(Self {
            primary: read(primary)?,
            secondary: secondary.map(read).transpose()?,
        })
    }

    fn id(key: &Dek) -> String {
        let hash = Sha256::digest(key.as_slice());
        format!(
            "local:{}",
            hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
        )
    }
}

#[async_trait]
impl KeyWrapper for LocalKeyWrapper {
    async fn wrap(&self, dek: &Dek) -> DomainResult<WrappedKey> {
        let key_id = Self::id(&self.primary);
        let kek = aes_kw::KekAes256::from(*self.primary);
        let ciphertext = kek.wrap_vec(dek.as_slice()).map_err(|_| key_error())?;
        Ok(WrappedKey {
            key_id,
            algorithm: "A256KW".into(),
            ciphertext,
        })
    }

    async fn unwrap(&self, wrapped: &WrappedKey) -> DomainResult<Dek> {
        if wrapped.algorithm != "A256KW" || wrapped.ciphertext.len() != 40 {
            return Err(key_error());
        }
        let key = std::iter::once(&self.primary)
            .chain(self.secondary.iter())
            .find(|key| Self::id(key) == wrapped.key_id)
            .ok_or_else(key_error)?;
        let kek = aes_kw::KekAes256::from(**key);
        let plain = Zeroizing::new(
            kek.unwrap_vec(&wrapped.ciphertext)
                .map_err(|_| key_error())?,
        );
        Ok(Zeroizing::new(
            plain.as_slice().try_into().map_err(|_| key_error())?,
        ))
    }
}

/// Shared, finite key-service budget. No failure can trigger plaintext fallback.
pub struct LimitedKeyWrapper {
    inner: std::sync::Arc<dyn KeyWrapper>,
    semaphore: tokio::sync::Semaphore,
    timeout: std::time::Duration,
}

impl LimitedKeyWrapper {
    pub fn new(
        inner: std::sync::Arc<dyn KeyWrapper>,
        concurrency: usize,
        timeout: std::time::Duration,
    ) -> DomainResult<Self> {
        if concurrency == 0 || timeout.is_zero() {
            return Err(key_error());
        }
        Ok(Self {
            inner,
            semaphore: tokio::sync::Semaphore::new(concurrency),
            timeout,
        })
    }
}

#[async_trait]
impl KeyWrapper for LimitedKeyWrapper {
    async fn wrap(&self, dek: &Dek) -> DomainResult<WrappedKey> {
        tokio::time::timeout(self.timeout, async {
            let _permit = self.semaphore.acquire().await.map_err(|_| key_error())?;
            for attempt in 0..3 {
                match self.inner.wrap(dek).await {
                    Ok(key) => return Ok(key),
                    Err(_) if attempt < 2 => {
                        tokio::time::sleep(std::time::Duration::from_millis(100 << attempt)).await
                    }
                    Err(_) => return Err(key_error()),
                }
            }
            Err(key_error())
        })
        .await
        .map_err(|_| key_error())?
    }

    async fn unwrap(&self, key: &WrappedKey) -> DomainResult<Dek> {
        tokio::time::timeout(self.timeout, async {
            let _permit = self.semaphore.acquire().await.map_err(|_| key_error())?;
            for attempt in 0..3 {
                match self.inner.unwrap(key).await {
                    Ok(dek) => return Ok(dek),
                    Err(_) if attempt < 2 => {
                        tokio::time::sleep(std::time::Duration::from_millis(100 << attempt)).await
                    }
                    Err(_) => return Err(key_error()),
                }
            }
            Err(key_error())
        })
        .await
        .map_err(|_| key_error())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rfc3394_aes256_key_wrap_known_answer() {
        fn decode(hex: &str) -> Vec<u8> {
            (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect()
        }
        let kek: [u8; 32] = std::array::from_fn(|i| i as u8);
        let dek = Zeroizing::new(
            decode("00112233445566778899aabbccddeeff000102030405060708090a0b0c0d0e0f")
                .try_into()
                .unwrap(),
        );
        let local = LocalKeyWrapper::from_keys(kek, None);
        let wrapped = local.wrap(&dek).await.unwrap();
        assert_eq!(wrapped.algorithm, "A256KW");
        assert_eq!(
            wrapped.ciphertext,
            decode(
                "28c9f404c4b810f4cbccB35cfb87f8263f5786e2d80ed326cbc7f0e71a99f43bfb988b9b7a02dd21"
            )
        );
        assert_eq!(*local.unwrap(&wrapped).await.unwrap(), *dek);
    }

    #[tokio::test]
    async fn local_rotation_accepts_old_version_without_rewriting_ciphertext() {
        let old = LocalKeyWrapper::from_keys([1; 32], None);
        let current = LocalKeyWrapper::from_keys([2; 32], Some([1; 32]));
        let dek = Zeroizing::new([9; 32]);
        let wrapped = old.wrap(&dek).await.unwrap();
        assert_eq!(*current.unwrap(&wrapped).await.unwrap(), *dek);
        let rewrapped = current.wrap(&dek).await.unwrap();
        assert_ne!(wrapped.key_id, rewrapped.key_id);
        assert!(old.unwrap(&rewrapped).await.is_err());
        let mut tampered = wrapped;
        tampered.ciphertext[0] ^= 1;
        assert!(current.unwrap(&tampered).await.is_err());
    }
}
