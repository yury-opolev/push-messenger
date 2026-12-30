use aes_gcm::aead::generic_array::GenericArray;
use push_audit::Label;
use push_audit::record::Timestamp;
use push_blob::keys::LocalKeyWrapper;
use std::collections::BTreeSet;
use uuid::Uuid;

use super::*;
use crate::erasure::{MemoryKeys, Month};

/// A key store whose lookups fail.
struct Broken;

#[async_trait]
impl DataKeys for Broken {
    async fn current(&self, _: Uuid, _: Month) -> Result<(KeyId, Dek), KeyError> {
        Err(KeyError::Wrap)
    }

    async fn key_for(&self, _: Uuid, _: Month, _: Timestamp) -> Result<(KeyId, Dek), KeyError> {
        Err(KeyError::Wrap)
    }

    async fn find(&self, _: &KeyId) -> Result<KeyState, KeyError> {
        Err(KeyError::Invalid("the store is down".into()))
    }

    async fn months(&self, _: Uuid, _: Month) -> Result<Vec<Month>, KeyError> {
        unreachable!("the test asks for no months")
    }

    async fn destroy(
        &self,
        _: Uuid,
        _: Month,
        _: &BTreeSet<Month>,
        _: &Label,
    ) -> Result<Vec<Month>, KeyError> {
        Err(KeyError::Wrap)
    }

    async fn subjects_through(&self, _: Month) -> Result<Vec<Uuid>, KeyError> {
        Err(KeyError::Wrap)
    }

    async fn unrecorded(&self) -> Result<Vec<crate::erasure::Destruction>, KeyError> {
        Err(KeyError::Wrap)
    }

    async fn mark_recorded(&self, _: Uuid, _: &[Month]) -> Result<(), KeyError> {
        Err(KeyError::Wrap)
    }
}

fn trail() -> Arc<LocalKeyWrapper> {
    Arc::new(LocalKeyWrapper::from_keys([3; 32], None))
}

fn month() -> Month {
    "2026-12".parse().unwrap()
}

/// A wrapped key as `CopyKeys::wrap` makes it, for `message` instead of a 32 byte key.
fn wrapped_by(key: &Dek, id: &KeyId, message: &[u8]) -> WrappedKey {
    let key_id = id.to_string();
    let nonce = [5u8; NONCE_BYTES];
    let payload = Payload {
        msg: message,
        aad: key_id.as_bytes(),
    };
    let sealed = Aes256Gcm::new(key.as_slice().into())
        .encrypt(GenericArray::from_slice(&nonce), payload)
        .unwrap();
    WrappedKey {
        key_id,
        algorithm: DATA_KEY.into(),
        ciphertext: [nonce.as_slice(), &sealed].concat(),
    }
}

async fn kept(subject: Uuid) -> (CopyKeys, KeyId, Dek) {
    let data = Arc::new(MemoryKeys::new(trail()));
    let (id, key) = data.current(subject, month()).await.unwrap();
    (CopyKeys::new(trail(), Some(data)), id, key)
}

#[tokio::test]
async fn a_key_of_an_account_opens_to_the_data_key_it_wrapped() {
    let (keys, id, key) = kept(Uuid::now_v7()).await;
    let dek: Dek = Zeroizing::new([7; 32]);

    let opened = keys.open(&wrapped_by(&key, &id, dek.as_slice())).await;

    assert_eq!(opened.unwrap().as_slice(), dek.as_slice());
}

#[tokio::test]
async fn a_key_of_an_account_is_gone_when_the_store_never_held_it() {
    let (keys, _, key) = kept(Uuid::now_v7()).await;
    let stranger = KeyId {
        subject: Uuid::now_v7(),
        month: month(),
        generation: 1,
    };

    let opened = keys.open(&wrapped_by(&key, &stranger, &[7; 32])).await;

    assert_eq!(opened.unwrap_err(), Unwrapped::Gone("key_missing".into()));
}

#[tokio::test]
async fn a_key_of_an_account_that_cannot_be_looked_up_fails_with_the_reason() {
    let keys = CopyKeys::new(trail(), Some(Arc::new(Broken)));
    let id = KeyId {
        subject: Uuid::now_v7(),
        month: month(),
        generation: 1,
    };
    let key: Dek = Zeroizing::new([1; 32]);

    let opened = keys.open(&wrapped_by(&key, &id, &[7; 32])).await;

    let Err(Unwrapped::Failed(reason)) = opened else {
        panic!("a failed lookup");
    };
    assert!(reason.contains("the store is down"), "{reason}");
}

#[tokio::test]
async fn a_wrapped_key_that_is_short_wrong_or_of_the_wrong_size_fails() {
    let (keys, id, key) = kept(Uuid::now_v7()).await;
    let mut tampered = wrapped_by(&key, &id, &[7; 32]);
    *tampered.ciphertext.last_mut().unwrap() ^= 1;
    let short = WrappedKey {
        ciphertext: vec![1; NONCE_BYTES - 1],
        ..tampered.clone()
    };
    let small = wrapped_by(&key, &id, &[7; 16]);

    let reasons = [
        keys.open(&short).await,
        keys.open(&tampered).await,
        keys.open(&small).await,
    ]
    .map(|opened| match opened {
        Err(Unwrapped::Failed(reason)) => reason,
        _ => panic!("a failure"),
    });

    assert_eq!(
        reasons,
        [
            "a wrapped key is too short",
            "a wrapped key does not open",
            "a data key has 32 bytes",
        ]
    );
}

#[tokio::test]
async fn a_key_of_an_account_fails_when_no_data_keys_are_kept() {
    let (_, id, key) = kept(Uuid::now_v7()).await;
    let keys = CopyKeys::new(trail(), None);

    let opened = keys.open(&wrapped_by(&key, &id, &[7; 32])).await;

    assert_eq!(
        opened.unwrap_err(),
        Unwrapped::Failed("no data keys are kept".into())
    );
}

#[tokio::test]
async fn a_key_of_the_trail_that_does_not_open_fails() {
    let keys = CopyKeys::new(trail(), None);
    let garbage = WrappedKey {
        key_id: "trail".into(),
        algorithm: "A256GCM".into(),
        ciphertext: vec![1; 8],
    };

    assert!(matches!(
        keys.open(&garbage).await,
        Err(Unwrapped::Failed(_))
    ));
}

#[tokio::test]
async fn the_fixed_and_unwrap_only_keys_never_wrap() {
    let dek: Dek = Zeroizing::new([2; 32]);
    let fixed = FixedKey(dek.clone());
    let only = UnwrapOnly(trail());

    assert!(fixed.wrap(&dek).await.is_err());
    assert!(only.wrap(&dek).await.is_err());
    let wrapped = trail().wrap(&dek).await.unwrap();
    assert_eq!(fixed.unwrap(&wrapped).await.unwrap(), dek);
    assert_eq!(only.unwrap(&wrapped).await.unwrap(), dek);
}
