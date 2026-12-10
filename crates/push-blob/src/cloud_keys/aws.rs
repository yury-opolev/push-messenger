use super::*;
use aws_sdk_kms::{
    Client,
    primitives::Blob,
    types::{EncryptionAlgorithmSpec, KeySpec, KeyState, KeyUsageType},
};

pub(super) struct Aws {
    client: Client,
    arn: String,
}
impl Aws {
    pub(super) async fn new(id: String, config: aws_types::SdkConfig) -> DomainResult<Self> {
        let client = Client::new(&config);
        let output = client.describe_key().key_id(id).send().await.map_err(|_| {
            config_error("AWS attachment KEK properties unavailable; grant kms:DescribeKey and verify key configuration")
        })?;
        let metadata = output.key_metadata().ok_or_else(key_error)?;
        if metadata.key_spec() != Some(&KeySpec::SymmetricDefault)
            || metadata.key_usage() != Some(&KeyUsageType::EncryptDecrypt)
            || metadata.key_state() != Some(&KeyState::Enabled)
            || !metadata.enabled()
            || !metadata
                .encryption_algorithms()
                .contains(&EncryptionAlgorithmSpec::SymmetricDefault)
        {
            return Err(config_error(
                "AWS attachment KEK must be an enabled SYMMETRIC_DEFAULT AES-256 encryption key",
            ));
        }
        let arn = metadata
            .arn()
            .filter(|arn| {
                let parts: Vec<_> = arn.split(':').collect();
                parts.len() == 6
                    && parts[0] == "arn"
                    && parts[2] == "kms"
                    && !parts[3].is_empty()
                    && !parts[4].is_empty()
                    && parts[5].starts_with("key/")
                    && parts[5].len() > 4
            })
            .ok_or_else(key_error)?
            .to_owned();
        Ok(Self { client, arn })
    }
}
impl CloudKey for Aws {
    fn allows(&self, id: &str) -> bool {
        id == self.arn
    }
}
#[async_trait]
impl KeyWrapper for Aws {
    async fn wrap(&self, dek: &Dek) -> DomainResult<WrappedKey> {
        let output = self
            .client
            .encrypt()
            .key_id(&self.arn)
            .encryption_algorithm(EncryptionAlgorithmSpec::SymmetricDefault)
            .plaintext(Blob::new(dek.as_slice()))
            .send()
            .await
            .map_err(|_| key_error())?;
        if output.key_id() != Some(self.arn.as_str())
            || output.encryption_algorithm() != Some(&EncryptionAlgorithmSpec::SymmetricDefault)
        {
            return Err(key_error());
        }
        let ciphertext = output
            .ciphertext_blob()
            .ok_or_else(key_error)?
            .as_ref()
            .to_vec();
        if ciphertext.is_empty() || ciphertext.len() > 6144 {
            return Err(key_error());
        }
        Ok(WrappedKey {
            key_id: self.arn.clone(),
            algorithm: "AWS-KMS-SYMMETRIC_DEFAULT".into(),
            ciphertext,
        })
    }

    async fn unwrap(&self, key: &WrappedKey) -> DomainResult<Dek> {
        if !self.allows(&key.key_id)
            || key.algorithm != "AWS-KMS-SYMMETRIC_DEFAULT"
            || key.ciphertext.is_empty()
            || key.ciphertext.len() > 6144
        {
            return Err(key_error());
        }
        let output = self
            .client
            .decrypt()
            .key_id(&self.arn)
            .encryption_algorithm(EncryptionAlgorithmSpec::SymmetricDefault)
            .ciphertext_blob(Blob::new(key.ciphertext.clone()))
            .send()
            .await
            .map_err(|_| key_error())?;
        if output.key_id() != Some(self.arn.as_str())
            || output.encryption_algorithm() != Some(&EncryptionAlgorithmSpec::SymmetricDefault)
        {
            return Err(key_error());
        }
        dek(output.plaintext().ok_or_else(key_error)?.as_ref().to_vec())
    }
}
