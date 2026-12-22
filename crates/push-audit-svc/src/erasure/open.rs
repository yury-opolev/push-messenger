use aes_gcm::aead::{Aead, Payload as AeadPayload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use push_audit::record::{Payload, SealedBody, Timestamp};
use serde_json::json;
use uuid::Uuid;

use super::seal::associated_data;
use super::{DataKeys, KeyError, KeyId, KeyState};

/// What a sealed payload gives back.
#[derive(Debug, PartialEq, Eq)]
pub enum Opened {
    Payload(Payload),
    /// The key is gone. `since` is when it was destroyed, if the store knows.
    Unrecoverable {
        since: Option<Timestamp>,
        reason: String,
    },
}

/// Opens the payload of the record `record_id`. A payload whose record, kind or key was
/// changed does not open.
pub async fn open(
    sealed: &SealedBody,
    record_id: Uuid,
    keys: &dyn DataKeys,
) -> Result<Opened, KeyError> {
    let id: KeyId = sealed.sealed.key_id.parse()?;
    let key = match keys.find(&id).await? {
        KeyState::Live(key) => key,
        KeyState::Destroyed { at, reason } => {
            return Ok(Opened::Unrecoverable {
                since: Some(at),
                reason,
            });
        }
        KeyState::Missing => {
            return Ok(Opened::Unrecoverable {
                since: None,
                reason: "key_missing".into(),
            });
        }
    };
    let nonce = &sealed.sealed.nonce.0;
    if nonce.len() != 12 {
        return Err(KeyError::Invalid("a nonce has 12 bytes".into()));
    }
    let aad = associated_data(record_id, sealed.kind, &sealed.sealed.key_id)?;
    let plain = Aes256Gcm::new(key.as_slice().into())
        .decrypt(
            Nonce::from_slice(nonce),
            AeadPayload {
                msg: &sealed.sealed.ciphertext.0,
                aad: &aad,
            },
        )
        .map_err(|_| KeyError::Invalid("the payload does not open with its key".into()))?;
    let plain: serde_json::Value = serde_json::from_slice(&plain).map_err(invalid)?;
    let payload = serde_json::from_value(json!({ "kind": sealed.kind, "payload": plain }))
        .map_err(invalid)?;
    Ok(Opened::Payload(payload))
}

fn invalid(error: serde_json::Error) -> KeyError {
    KeyError::Invalid(error.to_string())
}
