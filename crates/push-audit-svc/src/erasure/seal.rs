use std::sync::Arc;

use aes_gcm::aead::{Aead, Payload as AeadPayload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use push_audit::record::{ActorKind, AuditRecord, Body, RecordKind, Sealed, SealedBody};
use push_audit::{Bytes, canonical_json};
use rand::TryRngCore;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{DataKeys, KeyError, Month};

/// The account whose data key seals a record, or `None` when the record stays in the clear.
/// The payloads of people and agents are sealed, in kinds that have a family. The records of
/// the trail itself, of the service and of admins are not.
pub fn subject_of(record: &AuditRecord) -> Option<Uuid> {
    let account = matches!(record.actor.kind, ActorKind::Person | ActorKind::Agent);
    (account && record.body.kind().family().is_some()).then_some(record.actor.id)
}

/// Whether a record is sealed: it has a subject, and its payload is still in the clear.
pub fn should_seal(record: &AuditRecord) -> bool {
    subject_of(record).is_some() && matches!(record.body, Body::Plain(_))
}

/// Seals the payloads that [`should_seal`] selects, with the data keys of `keys`.
#[derive(Clone)]
pub struct Sealer {
    keys: Arc<dyn DataKeys>,
}

impl Sealer {
    pub fn new(keys: Arc<dyn DataKeys>) -> Sealer {
        Sealer { keys }
    }

    /// The record with its payload sealed, or the record itself when it stays in the clear.
    pub async fn seal(&self, record: AuditRecord) -> Result<AuditRecord, KeyError> {
        if !should_seal(&record) {
            return Ok(record);
        }
        seal_with(record, self.keys.as_ref()).await
    }
}

/// What the seal binds to the ciphertext: the record, its kind and its key.
pub(super) fn associated_data(
    id: Uuid,
    kind: RecordKind,
    key_id: &str,
) -> Result<Vec<u8>, KeyError> {
    let value = json!({ "id": id, "key_id": key_id, "kind": kind.as_str() });
    canonical_json(&value)
        .map(String::into_bytes)
        .map_err(|error| KeyError::Invalid(error.to_string()))
}

async fn seal_with(mut record: AuditRecord, keys: &dyn DataKeys) -> Result<AuditRecord, KeyError> {
    let Body::Plain(payload) = &record.body else {
        return Ok(record);
    };
    let kind = payload.kind();
    let month = Month::of(record.occurred_at.day());
    let (key_id, key) = keys
        .key_for(record.actor.id, month, record.occurred_at)
        .await?;
    let plain = serde_json::to_value(payload)
        .ok()
        .and_then(|mut value| value.get_mut("payload").map(Value::take))
        .ok_or_else(|| KeyError::Invalid("a payload cannot be written".into()))?;
    let text = canonical_json(&plain).map_err(|error| KeyError::Invalid(error.to_string()))?;
    let key_id = key_id.to_string();
    let mut nonce = [0u8; 12];
    rand::rngs::OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|_| KeyError::Wrap)?;
    let aad = associated_data(record.id, kind, &key_id)?;
    let ciphertext = Aes256Gcm::new(key.as_slice().into())
        .encrypt(
            Nonce::from_slice(&nonce),
            AeadPayload {
                msg: text.as_bytes(),
                aad: &aad,
            },
        )
        .map_err(|_| KeyError::Wrap)?;
    record.body = Body::Sealed(SealedBody {
        kind,
        sealed: Sealed {
            key_id,
            nonce: Bytes(nonce.to_vec()),
            ciphertext: Bytes(ciphertext),
        },
    });
    Ok(record)
}
