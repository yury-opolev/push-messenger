//! The trail key must not be the attachment key. Settings name keys in many ways, so the keys
//! are compared as loaded: local keys by their bytes, cloud keys by the key id that wrapping
//! resolves, which may add a version to the configured id.

use push_blob::keys::KeyWrapper;
use zeroize::Zeroizing;

use crate::config::StartupError;
use crate::keys::TrailKey;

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
        TrailKey::Cloud(_) => {
            let resolved = resolved_id(wrapper).await?;
            attachment_ids(lookup).any(|id| same_key(&id, &resolved))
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

fn attachment_ids(
    lookup: &(dyn Fn(&str) -> Option<String> + Sync),
) -> impl Iterator<Item = String> {
    let primary = lookup("PUSH_ATTACHMENT_KEY_ID");
    let others = lookup("PUSH_ATTACHMENT_KEY_UNWRAP_IDS").unwrap_or_default();
    let others: Vec<String> = others.split(',').map(|id| id.trim().to_string()).collect();
    primary
        .into_iter()
        .chain(others)
        .filter(|id| !id.is_empty())
}

/// The key id that the trail key writes into a wrapped data key.
async fn resolved_id(wrapper: &dyn KeyWrapper) -> Result<String, StartupError> {
    let probe = Zeroizing::new([0; 32]);
    let wrapped = wrapper.wrap(&probe).await.map_err(|_| StartupError::Key)?;
    Ok(wrapped.key_id)
}

/// Whether two key ids name the same key: equal, or one is the other with a version.
fn same_key(configured: &str, resolved: &str) -> bool {
    let normal = |id: &str| id.trim().trim_end_matches('/').to_ascii_lowercase();
    let (configured, resolved) = (normal(configured), normal(resolved));
    configured == resolved
        || resolved.starts_with(&format!("{configured}/"))
        || configured.starts_with(&format!("{resolved}/"))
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
    async fn a_cloud_trail_key_that_resolves_to_an_attachment_key_is_refused() {
        let wrapper = LocalKeyWrapper::from_keys([6; 32], None);
        let resolved = resolved_id(&wrapper).await.unwrap();
        let key = TrailKey::Cloud(BTreeMap::new());
        let versioned = format!("{resolved}/version-2");
        let names = BTreeMap::from([
            (
                "PUSH_ATTACHMENT_KEY_ID",
                "https://other.example.test/keys/files".to_string(),
            ),
            (
                "PUSH_ATTACHMENT_KEY_UNWRAP_IDS",
                format!(" , {}/", resolved.to_uppercase()),
            ),
        ]);

        let shared = check(&key, &wrapper, &|name| names.get(name).cloned()).await;

        assert!(matches!(shared, Err(StartupError::SharedKey)));
        assert!(same_key(&resolved, &versioned));
        assert!(!same_key(
            "https://vault/keys/trail",
            "https://vault/keys/trail-2"
        ));
        assert!(check(&key, &wrapper, &|_| None).await.is_ok());
    }
}
