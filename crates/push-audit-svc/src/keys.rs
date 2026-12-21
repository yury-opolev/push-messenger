//! The trail key: a key of its own, never the key of attachments or of the chat database.
//!
//! It wraps the data key of each archive object, as the attachment key does for attachments.
//! `local` reads 32-byte key files. The cloud providers are those of attachments, under the
//! `PUSH_AUDIT_KEY_*` names.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use push_blob::keys::{KeyWrapper, LocalKeyWrapper};

use crate::config::StartupError;
use crate::key_ids::canonical_key;

pub const PROVIDER: &str = "PUSH_AUDIT_KEY_PROVIDER";
pub const FILE: &str = "PUSH_AUDIT_KEY_FILE";
pub const FILE_SECONDARY: &str = "PUSH_AUDIT_KEY_FILE_SECONDARY";
pub const ID: &str = "PUSH_AUDIT_KEY_ID";
pub const UNWRAP_IDS: &str = "PUSH_AUDIT_KEY_UNWRAP_IDS";

/// The cloud variables, each with the attachment variable it stands for.
const CLOUD: [(&str, &str); 4] = [
    (PROVIDER, "PUSH_ATTACHMENT_KEY_PROVIDER"),
    (ID, "PUSH_ATTACHMENT_KEY_ID"),
    (UNWRAP_IDS, "PUSH_ATTACHMENT_KEY_UNWRAP_IDS"),
    (
        "PUSH_AUDIT_KEK_MIN_RSA_BITS",
        "PUSH_ATTACHMENT_KEK_MIN_RSA_BITS",
    ),
];

/// Where the trail key is. `Debug` shows no paths or key ids.
#[derive(Clone, PartialEq, Eq)]
pub enum TrailKey {
    Local {
        primary: PathBuf,
        secondary: Option<PathBuf>,
    },
    /// The cloud variables, under the attachment names that the key providers read.
    Cloud(BTreeMap<&'static str, String>),
}

impl std::fmt::Debug for TrailKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrailKey::Local { .. } => formatter.write_str("TrailKey::Local"),
            TrailKey::Cloud(_) => formatter.write_str("TrailKey::Cloud"),
        }
    }
}

impl TrailKey {
    /// Reads the key settings. A local key file that is also an attachment key file is
    /// refused, and cloud key ids must be full ids. [`TrailKey::build`] compares the keys.
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<TrailKey, StartupError> {
        let get = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
        let provider = get(PROVIDER).ok_or(StartupError::Missing(PROVIDER))?;
        if provider == "local" {
            let primary = get(FILE).ok_or(StartupError::Missing(FILE))?;
            let secondary = get(FILE_SECONDARY);
            let attachment = [
                get("PUSH_ATTACHMENT_KEY_FILE"),
                get("PUSH_ATTACHMENT_KEY_FILE_SECONDARY"),
            ];
            if [Some(&primary), secondary.as_ref()]
                .into_iter()
                .flatten()
                .any(|file| attachment.contains(&Some(file.clone())))
            {
                return Err(StartupError::SharedKey);
            }
            return Ok(TrailKey::Local {
                primary: primary.into(),
                secondary: secondary.map(PathBuf::from),
            });
        }
        let id = get(ID).ok_or(StartupError::Missing(ID))?;
        for (name, value) in [(ID, Some(id)), (UNWRAP_IDS, get(UNWRAP_IDS))] {
            let value = value.unwrap_or_default();
            if crate::key_distinct::ids(&value).any(|id| canonical_key(id).is_none()) {
                return Err(StartupError::Invalid {
                    name,
                    reason: "must hold full key ids: a Key Vault key URL, a KMS key ARN or a \
                             Cloud KMS key name"
                        .into(),
                });
            }
        }
        let values = CLOUD
            .iter()
            .filter_map(|(audit, attachment)| get(audit).map(|value| (*attachment, value)))
            .collect();
        Ok(TrailKey::Cloud(values))
    }

    /// The key wrapper. Cloud providers read their identity from `lookup`. A key that loads
    /// as one of the attachment keys that `lookup` names is refused.
    pub async fn build(
        &self,
        lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<Arc<dyn KeyWrapper>, StartupError> {
        let wrapper = self.wrapper(lookup).await?;
        crate::key_distinct::check(self, wrapper.as_ref(), lookup).await?;
        Ok(wrapper)
    }

    async fn wrapper(
        &self,
        lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<Arc<dyn KeyWrapper>, StartupError> {
        let refused = |_| StartupError::Key;
        match self {
            TrailKey::Local { primary, secondary } => {
                let wrapper = LocalKeyWrapper::from_files(primary, secondary.as_deref());
                Ok(Arc::new(wrapper.map_err(refused)?))
            }
            TrailKey::Cloud(values) => {
                let translated = |name: &str| match values.get(name) {
                    Some(value) => Some(value.clone()),
                    None if name.starts_with("PUSH_ATTACHMENT_") => None,
                    None => lookup(name),
                };
                push_blob::cloud_keys::build(&translated)
                    .await
                    .map_err(refused)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }
    }

    #[test]
    fn a_local_key_needs_its_own_file() {
        let local = TrailKey::from_lookup(&lookup(&[(PROVIDER, "local"), (FILE, "/keys/trail")]));
        assert_eq!(
            local.unwrap(),
            TrailKey::Local {
                primary: "/keys/trail".into(),
                secondary: None
            }
        );
        let missing = TrailKey::from_lookup(&lookup(&[(PROVIDER, "local")]));
        assert!(matches!(missing, Err(StartupError::Missing(FILE))));
        let shared = TrailKey::from_lookup(&lookup(&[
            (PROVIDER, "local"),
            (FILE, "/keys/new"),
            (FILE_SECONDARY, "/keys/attachments"),
            ("PUSH_ATTACHMENT_KEY_FILE", "/keys/attachments"),
        ]));
        assert!(matches!(shared, Err(StartupError::SharedKey)));
        assert!(matches!(
            TrailKey::from_lookup(&lookup(&[])),
            Err(StartupError::Missing(PROVIDER))
        ));
    }

    #[test]
    fn a_cloud_key_is_read_under_the_attachment_names_but_never_is_the_attachment_key() {
        let cloud = TrailKey::from_lookup(&lookup(&[
            (PROVIDER, "aws-kms"),
            (ID, "arn:aws:kms:eu-west-1:000000000000:key/trail"),
            (
                "PUSH_ATTACHMENT_KEY_ID",
                "arn:aws:kms:eu-west-1:000000000000:key/files",
            ),
        ]))
        .unwrap();
        let TrailKey::Cloud(values) = &cloud else {
            panic!("{cloud:?}");
        };
        assert_eq!(values["PUSH_ATTACHMENT_KEY_PROVIDER"], "aws-kms");
        assert_eq!(format!("{cloud:?}"), "TrailKey::Cloud");

        for (name, value) in [
            (ID, "alias/trail"),
            (UNWRAP_IDS, "arn:aws:kms:eu-west-1:0:alias/x"),
        ] {
            let mut pairs = vec![(PROVIDER, "aws-kms"), (ID, "arn:aws:kms:eu-west-1:0:key/t")];
            pairs.push((name, value));
            let refused = TrailKey::from_lookup(&|wanted: &str| {
                let found = pairs.iter().rev().find(|(key, _)| *key == wanted);
                found.map(|(_, value)| value.to_string())
            });
            assert!(
                matches!(refused, Err(StartupError::Invalid { name: refused, .. }) if refused == name)
            );
        }
        let missing = TrailKey::from_lookup(&lookup(&[(PROVIDER, "aws-kms")]));
        assert!(matches!(missing, Err(StartupError::Missing(ID))));
    }

    #[tokio::test]
    async fn a_local_key_file_builds_a_wrapper_and_a_bad_provider_does_not() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("trail.key");
        std::fs::write(&file, [3; 32]).unwrap();
        let local = TrailKey::Local {
            primary: file,
            secondary: None,
        };
        let no_environment = |_: &str| None;
        assert!(local.build(&no_environment).await.is_ok());
        let unreadable = TrailKey::Local {
            primary: directory.path().join("absent"),
            secondary: None,
        };
        assert!(matches!(
            unreadable.build(&no_environment).await,
            Err(StartupError::Key)
        ));
        assert_eq!(format!("{unreadable:?}"), "TrailKey::Local");

        let values = BTreeMap::from([("PUSH_ATTACHMENT_KEY_PROVIDER", "unknown".to_string())]);
        let environment = |name: &str| (name == "PUSH_ATTACHMENT_KEY_ID").then(|| "x".to_string());
        let cloud = TrailKey::Cloud(values);
        assert!(matches!(
            cloud.build(&environment).await,
            Err(StartupError::Key)
        ));
    }
}
