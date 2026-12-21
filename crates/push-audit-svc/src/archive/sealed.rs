//! Envelope encryption of archive and staging objects with the trail's own key.
//!
//! Each object gets a fresh data key, wrapped by the trail key. The object is one line of
//! JSON, the header, then the AES-256-GCM ciphertext of the compressed text. The header is
//! the associated data, so an object with a changed header does not open. A data key seals
//! one object only, so the nonce is fixed.

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use push_blob::keys::{Dek, KeyWrapper, WrappedKey};
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::ArchiveError;
use super::format_jsonl::{compress, decompress};

const CIPHER: &str = "A256GCM";
const COMPRESSION: &str = "zstd";
const NONCE: [u8; 12] = [0; 12];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    v: u32,
    cipher: String,
    compression: String,
    key: WrappedKey,
    /// The outbox rows a staging part holds, so a restart can remove them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    outbox: Vec<i64>,
}

/// The contents of an opened object.
#[derive(Debug, PartialEq, Eq)]
pub struct Opened {
    pub text: String,
    pub outbox: Vec<i64>,
}

/// Compresses and seals `text` with a fresh data key.
pub async fn seal(
    keys: &dyn KeyWrapper,
    text: &str,
    outbox: Vec<i64>,
) -> Result<Vec<u8>, ArchiveError> {
    let compressed = compress(text)?;
    let mut data_key: Dek = Zeroizing::new([0; 32]);
    rand::rngs::OsRng
        .try_fill_bytes(data_key.as_mut())
        .map_err(|_| ArchiveError::Key)?;
    let header = Header {
        v: 1,
        cipher: CIPHER.into(),
        compression: COMPRESSION.into(),
        key: keys.wrap(&data_key).await.map_err(|_| ArchiveError::Key)?,
        outbox,
    };
    let mut sealed = serde_json::to_vec(&header).map_err(invalid)?;
    let payload = Payload {
        msg: &compressed,
        aad: &sealed,
    };
    let ciphertext = cipher(&data_key)
        .encrypt(Nonce::from_slice(&NONCE), payload)
        .map_err(|_| ArchiveError::Key)?;
    sealed.push(b'\n');
    sealed.extend(ciphertext);
    Ok(sealed)
}

/// Opens a sealed object and expands its text.
pub async fn open(keys: &dyn KeyWrapper, sealed: &[u8]) -> Result<Opened, ArchiveError> {
    let split = sealed
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(|| invalid("the object has no header"))?;
    let (head, ciphertext) = (&sealed[..split], &sealed[split + 1..]);
    let header: Header = serde_json::from_slice(head).map_err(invalid)?;
    if header.v != 1 || header.cipher != CIPHER || header.compression != COMPRESSION {
        return Err(invalid("the object has an unknown format"));
    }
    let data_key = keys
        .unwrap(&header.key)
        .await
        .map_err(|_| ArchiveError::Key)?;
    let payload = Payload {
        msg: ciphertext,
        aad: head,
    };
    let compressed = cipher(&data_key)
        .decrypt(Nonce::from_slice(&NONCE), payload)
        .map_err(|_| invalid("the object does not open with its key"))?;
    Ok(Opened {
        text: decompress(&compressed)?,
        outbox: header.outbox,
    })
}

fn cipher(data_key: &Dek) -> Aes256Gcm {
    Aes256Gcm::new(data_key.as_slice().into())
}

fn invalid(reason: impl std::fmt::Display) -> ArchiveError {
    ArchiveError::Invalid(reason.to_string())
}

#[cfg(test)]
mod tests {
    use push_blob::keys::LocalKeyWrapper;

    use super::*;

    #[tokio::test]
    async fn a_sealed_object_opens_only_with_the_trail_key_and_unchanged() {
        let trail = LocalKeyWrapper::from_keys([7; 32], None);
        let other = LocalKeyWrapper::from_keys([8; 32], None);

        let sealed = seal(&trail, "line one\nline two\n", vec![4, 5])
            .await
            .unwrap();

        let opened = open(&trail, &sealed).await.unwrap();
        assert_eq!(opened.text, "line one\nline two\n");
        assert_eq!(opened.outbox, [4, 5]);
        assert!(!sealed.windows(8).any(|window| window == b"line one"));
        assert!(matches!(
            open(&other, &sealed).await,
            Err(ArchiveError::Key)
        ));
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(matches!(
            open(&trail, &changed).await,
            Err(ArchiveError::Invalid(_))
        ));
        let header = sealed.replacen_header("[4,5]", "[4,6]");
        assert!(matches!(
            open(&trail, &header).await,
            Err(ArchiveError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn an_object_without_a_known_header_is_refused() {
        let trail = LocalKeyWrapper::from_keys([7; 32], None);
        let sealed = seal(&trail, "text\n", Vec::new()).await.unwrap();
        let text = String::from_utf8_lossy(&sealed).into_owned();
        assert!(!text.contains("outbox"));

        for bytes in [
            b"no header at all".to_vec(),
            b"{\"v\":1}\nrest".to_vec(),
            sealed.replacen_header("\"v\":1", "\"v\":2"),
        ] {
            assert!(matches!(
                open(&trail, &bytes).await,
                Err(ArchiveError::Invalid(_))
            ));
        }
    }

    trait ReplaceHeader {
        fn replacen_header(&self, from: &str, to: &str) -> Vec<u8>;
    }

    impl ReplaceHeader for Vec<u8> {
        fn replacen_header(&self, from: &str, to: &str) -> Vec<u8> {
            let split = self.iter().position(|byte| *byte == b'\n').unwrap();
            let head = String::from_utf8(self[..split].to_vec()).unwrap();
            let mut changed = head.replacen(from, to, 1).into_bytes();
            changed.extend_from_slice(&self[split..]);
            changed
        }
    }
}
