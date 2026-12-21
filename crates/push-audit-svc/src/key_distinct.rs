//! The trail key must not be the attachment key. Settings name keys in many ways, so the keys
//! are compared as loaded: local keys by their bytes, cloud keys by their canonical ids. On
//! the trail's side these are the configured ids and the id that wrapping resolves. On the
//! attachments' side they are the configured key and unwrap ids, which must be full ids.

use std::collections::BTreeMap;

use push_blob::keys::KeyWrapper;
use zeroize::Zeroizing;

use crate::config::StartupError;
use crate::key_ids::canonical_key;
use crate::keys::TrailKey;

const ATTACHMENT_IDS: [&str; 2] = ["PUSH_ATTACHMENT_KEY_ID", "PUSH_ATTACHMENT_KEY_UNWRAP_IDS"];

/// Refuses a trail key that is one of the attachment keys that `lookup` names.
pub async fn check(
    key: &TrailKey,
    wrapper: &dyn KeyWrapper,
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<(), StartupError> {
    let shared = match key {
        TrailKey::Local { primary, secondary } => {
            let trail = [Some(primary.as_path()), secondary.as_deref()];
            let trail: Vec<Vec<u8>> = trail.into_iter().flatten().filter_map(read).collect();
            attachment_files(lookup).any(|bytes| trail.contains(&bytes))
        }
        TrailKey::Cloud(values) => {
            let mut trail = trail_keys(values);
            trail.extend(canonical_key(&resolved_id(wrapper).await?));
            attachment_keys(lookup)?
                .iter()
                .any(|key| trail.contains(key))
        }
    };
    if shared {
        return Err(StartupError::SharedKey);
    }
    Ok(())
}

fn read(path: &std::path::Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

fn attachment_files(
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
) -> impl Iterator<Item = Vec<u8>> {
    [
        "PUSH_ATTACHMENT_KEY_FILE",
        "PUSH_ATTACHMENT_KEY_FILE_SECONDARY",
    ]
    .into_iter()
    .filter_map(lookup)
    .filter_map(|path| read(std::path::Path::new(&path)))
}

/// The ids in a comma-separated value, without empty entries.
pub fn ids(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(str::trim).filter(|id| !id.is_empty())
}

/// The canonical keys of the trail's configured ids, kept under the attachment names.
fn trail_keys(values: &BTreeMap<&'static str, String>) -> Vec<String> {
    let configured = ATTACHMENT_IDS.iter().filter_map(|name| values.get(name));
    configured
        .flat_map(|value| ids(value).filter_map(canonical_key).collect::<Vec<_>>())
        .collect()
}

/// The canonical keys of the attachment ids. An id that is not full is refused: the trail key
/// could not be proven distinct from it.
fn attachment_keys(
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<Vec<String>, StartupError> {
    let mut keys = Vec::new();
    for name in ATTACHMENT_IDS {
        for id in ids(&lookup(name).unwrap_or_default()) {
            keys.push(canonical_key(id).ok_or(StartupError::Invalid {
                name,
                reason: "must hold full key ids, so the trail key can be proven distinct".into(),
            })?);
        }
    }
    Ok(keys)
}

/// The key id that the trail key writes into a wrapped data key.
async fn resolved_id(wrapper: &dyn KeyWrapper) -> Result<String, StartupError> {
    let probe = Zeroizing::new([0; 32]);
    let wrapped = wrapper.wrap(&probe).await.map_err(|_| StartupError::Key)?;
    Ok(wrapped.key_id)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use push_blob::keys::LocalKeyWrapper;

    use super::*;

    #[tokio::test]
    async fn a_local_trail_key_with_the_bytes_of_an_attachment_key_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let (trail, copy, other) = (
            directory.path().join("trail"),
            directory.path().join("copy"),
            directory.path().join("other"),
        );
        std::fs::write(&trail, [6; 32]).unwrap();
        std::fs::write(&copy, [6; 32]).unwrap();
        std::fs::write(&other, [7; 32]).unwrap();
        let key = TrailKey::Local {
            primary: trail,
            secondary: None,
        };
        let wrapper = LocalKeyWrapper::from_keys([6; 32], None);
        let attachment = |path: &std::path::Path| {
            let path = path.to_str().unwrap().to_string();
            move |name: &str| (name == "PUSH_ATTACHMENT_KEY_FILE").then(|| path.clone())
        };

        let shared = check(&key, &wrapper, &attachment(&copy)).await;
        let distinct = check(&key, &wrapper, &attachment(&other)).await;

        assert!(matches!(shared, Err(StartupError::SharedKey)));
        assert!(distinct.is_ok());
    }

    #[tokio::test]
    async fn a_cloud_trail_key_that_shares_a_canonical_key_with_an_attachment_key_is_refused() {
        let wrapper = LocalKeyWrapper::from_keys([6; 32], None);
        let trail = "https://trail.vault.azure.net/keys/audit";
        let unwrap = "projects/p/locations/l/keyRings/r/cryptoKeys/old";
        let key = TrailKey::Cloud(BTreeMap::from([
            ("PUSH_ATTACHMENT_KEY_ID", trail.to_string()),
            ("PUSH_ATTACHMENT_KEY_UNWRAP_IDS", unwrap.to_string()),
        ]));
        let attachment = |names: BTreeMap<&'static str, &'static str>| {
            move |name: &str| names.get(name).map(|value| value.to_string())
        };

        let versioned = attachment(BTreeMap::from([(
            "PUSH_ATTACHMENT_KEY_ID",
            "https://TRAIL.vault.azure.net/keys/Audit/0123",
        )]));
        let unwrap_only = attachment(BTreeMap::from([
            (
                "PUSH_ATTACHMENT_KEY_ID",
                "arn:aws:kms:eu-west-1:000000000000:key/files",
            ),
            (
                "PUSH_ATTACHMENT_KEY_UNWRAP_IDS",
                " , projects/p/locations/l/keyRings/r/cryptoKeys/old/cryptoKeyVersions/2",
            ),
        ]));
        let distinct = attachment(BTreeMap::from([(
            "PUSH_ATTACHMENT_KEY_ID",
            "https://trail.vault.azure.net/keys/files",
        )]));
        let alias = attachment(BTreeMap::from([("PUSH_ATTACHMENT_KEY_ID", "alias/files")]));

        for shared in [
            &versioned as &(dyn Fn(&str) -> Option<String> + Sync),
            &unwrap_only,
        ] {
            assert!(matches!(
                check(&key, &wrapper, shared).await,
                Err(StartupError::SharedKey)
            ));
        }
        assert!(check(&key, &wrapper, &distinct).await.is_ok());
        assert!(matches!(
            check(&key, &wrapper, &alias).await,
            Err(StartupError::Invalid {
                name: "PUSH_ATTACHMENT_KEY_ID",
                ..
            })
        ));
        assert!(check(&key, &wrapper, &|_| None).await.is_ok());
    }
}
