use super::TokenStore;
use zeroize::Zeroizing;
mod envelope;
mod files;
mod native_list;
#[cfg(any(test, windows))]
mod protected;
#[cfg(windows)]
mod windows;

/// AES-256-GCM files with user-protected keys.
pub struct SecureStore;

#[cfg(windows)]
type PlatformKeys = protected::ProtectedKeys<NativeKeys, windows::UserProtection>;
#[cfg(not(windows))]
type PlatformKeys = NativeKeys;

struct NativeKeys {
    service: String,
    group: Option<String>,
}
const KEY_SERVICE: &str = "push-agent-tray.mcp.keys";

impl Default for NativeKeys {
    fn default() -> Self {
        Self {
            service: KEY_SERVICE.to_owned(),
            group: None,
        }
    }
}

impl envelope::Keys for NativeKeys {
    fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        match keyring::Entry::new(&self.service, id)
            .map_err(|_| "OS secure store unavailable")?
            .get_secret()
        {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err("OS secure store unavailable".into()),
        }
    }
    fn set(&self, id: &str, value: &[u8]) -> Result<(), String> {
        #[cfg(windows)]
        return windows::set(&self.service, id, value);
        #[cfg(not(windows))]
        keyring::Entry::new(&self.service, id)
            .map_err(|_| "OS secure store unavailable")?
            .set_secret(value)
            .map_err(|_| "OS secure store write failed".into())
    }
    fn clear(&self, id: &str) -> Result<(), String> {
        delete(keyring::Entry::new(&self.service, id).map_err(|_| "OS secure store unavailable")?)
    }
    fn list(&self, group: Option<&str>) -> Result<Vec<String>, String> {
        if self
            .group
            .as_deref()
            .is_some_and(|scope| group.is_some_and(|g| g != scope))
        {
            return Err("OS secure store unavailable".into());
        }
        let group = group.or(self.group.as_deref());
        Ok(native_list::list(&self.service, group)?
            .into_iter()
            .filter(|key| {
                envelope::versioned_group(key)
                    .is_some_and(|g| group.is_none_or(|wanted| envelope::same_group(wanted, g)))
            })
            .collect())
    }
    fn legacy(&self, key: &str) -> Result<Option<String>, String> {
        let e = entry(key)?;
        #[cfg(windows)]
        let result = e.get_secret().map(|bytes| {
            let bytes = Zeroizing::new(bytes);
            std::str::from_utf8(&bytes)
                .map(str::to_owned)
                .map_err(|_| "invalid stored credential".into())
        });
        #[cfg(not(windows))]
        let result = e.get_password().map(Ok);
        match result {
            Ok(value) => value.map(Some),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err("OS secure store unavailable".into()),
        }
    }
    fn clear_legacy(&self, key: &str) -> Result<(), String> {
        delete(entry(key)?)
    }
}

fn delete(entry: keyring::Entry) -> Result<(), String> {
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("OS secure store deletion failed".into()),
    }
}

fn platform_keys(root: &std::path::Path, keys: NativeKeys) -> PlatformKeys {
    #[cfg(windows)]
    {
        protected::ProtectedKeys::new(root.to_owned(), keys, windows::UserProtection)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        keys
    }
}

fn native() -> Result<envelope::Envelope<PlatformKeys>, String> {
    let root = files::root()?;
    Ok(envelope::Envelope {
        keys: platform_keys(&root, NativeKeys::default()),
        root,
    })
}

pub(super) fn public_error(error: &str) -> Option<&str> {
    if ["write", "read"]
        .iter()
        .any(|operation| native_error_code(error, operation).is_some())
    {
        return Some(error);
    }
    match error {
        "credential exceeds encrypted file limit"
        | "credential profile directory unavailable"
        | "credential directory must be inside the user profile"
        | "credential directory must be absolute"
        | "unsafe encrypted credential directory"
        | "encrypted credential directory unavailable"
        | "cannot create private credential directory"
        | "unsafe encrypted credential file"
        | "encrypted credential file unreadable; sign in again"
        | "encrypted credential file missing; sign in again"
        | "encrypted credential key missing; sign in again"
        | "invalid encrypted credential; sign in again"
        | "encrypted credential authentication failed; sign in again"
        | "encrypted credential file write failed"
        | "encrypted credential file deletion failed"
        | "credential randomness unavailable"
        | "credential encryption failed"
        | "OS secure store unavailable"
        | "OS secure store write failed"
        | "credential name exceeds OS secure store limit"
        | "OS secure store deletion failed"
        | "secure store worker unavailable" => Some(error),
        _ => None,
    }
}

pub(super) fn invalid_record(error: &str) -> bool {
    matches!(
        error,
        "invalid stored credential"
            | "encrypted credential file unreadable; sign in again"
            | "encrypted credential file missing; sign in again"
            | "encrypted credential key missing; sign in again"
            | "invalid encrypted credential; sign in again"
            | "encrypted credential authentication failed; sign in again"
    ) || native_error_code(error, "read")
        .is_some_and(|code| matches!(code, 13 | 0x80090005 | 0x8009000b))
}

fn native_error_code(error: &str, operation: &str) -> Option<u32> {
    let prefix = format!("OS secure store {operation} failed (Win32 error ");
    let code = error.strip_prefix(&prefix)?.strip_suffix(')')?;
    if !code.is_empty() && code.bytes().all(|byte| byte.is_ascii_digit()) {
        code.parse().ok()
    } else {
        None
    }
}

#[async_trait::async_trait]
impl TokenStore for SecureStore {
    async fn cleanup(&self) -> Result<(), String> {
        tokio::task::spawn_blocking(|| native()?.cleanup())
            .await
            .map_err(|_| "OS secure store unavailable")?
    }
    async fn get(&self, key: &str) -> Result<Option<String>, String> {
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || native()?.get(&key))
            .await
            .map_err(|_| "OS secure store unavailable")?
    }

    async fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let key = key.to_owned();
        let value = Zeroizing::new(value.to_owned());
        tokio::task::spawn_blocking(move || native()?.set(&key, &value))
            .await
            .map_err(|_| "OS secure store unavailable")?
    }

    async fn clear(&self, key: &str) -> Result<(), String> {
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || native()?.clear(&key))
            .await
            .map_err(|_| "OS secure store unavailable")?
    }
}

fn entry(key: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("push-agent-tray.mcp", key)
        .map_err(|_| "OS secure store unavailable".into())
}

#[cfg(all(test, windows))]
pub(super) struct SyntheticStore {
    inner: envelope::Envelope<PlatformKeys>,
    connection: String,
}

#[cfg(all(test, windows))]
impl SyntheticStore {
    pub fn new(connection: String) -> Self {
        let isolation = oauth2::CsrfToken::new_random();
        let root = files::root()
            .unwrap()
            .join(format!("synthetic-{}", isolation.secret()));
        let keys = NativeKeys {
            service: format!("{KEY_SERVICE}.synthetic-{}", &isolation.secret()[..16]),
            group: Some(envelope::id(&connection)),
        };
        Self {
            inner: envelope::Envelope {
                keys: platform_keys(&root, keys),
                root,
            },
            connection,
        }
    }
}

#[cfg(all(test, windows))]
impl Drop for SyntheticStore {
    fn drop(&mut self) {
        self.inner.clear(&self.connection).unwrap();
        std::fs::remove_dir(&self.inner.root).unwrap();
    }
}

#[cfg(all(test, windows))]
#[async_trait::async_trait]
impl TokenStore for SyntheticStore {
    async fn cleanup(&self) -> Result<(), String> {
        self.inner.cleanup()
    }
    async fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.inner.get(key)
    }
    async fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.inner.set(key, value)
    }
    async fn clear(&self, key: &str) -> Result<(), String> {
        self.inner.clear(key)
    }
}

#[cfg(all(test, windows))]
mod protected_key_tests {
    use super::*;

    #[tokio::test]
    async fn native_keys_are_private_dpapi_files_and_rotate_on_resave() {
        let connection = format!("dpapi-{}", oauth2::CsrfToken::new_random().secret());
        let store = SyntheticStore::new(connection.clone());
        let value = "SYNTHETIC_REFRESH_ONLY";
        store.set(&connection, value).await.unwrap();
        assert_eq!(
            store.get(&connection).await.unwrap().as_deref(),
            Some(value)
        );
        let first = key_files(&store.inner.root);
        assert_eq!(first.len(), 1, "keys must not depend on Credential Manager");
        assert!(files::validate_file(&first[0]).unwrap());
        let protected = std::fs::read(&first[0]).unwrap();
        assert!(!protected.is_empty());
        store.set(&connection, value).await.unwrap();
        let second = key_files(&store.inner.root);
        assert_eq!(second.len(), 1);
        assert_ne!(first, second, "each save must use a fresh key");
        assert_eq!(
            store.get(&connection).await.unwrap().as_deref(),
            Some(value)
        );
        store.clear(&connection).await.unwrap();
        assert!(key_files(&store.inner.root).is_empty());
    }

    fn key_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("key-") && name.ends_with(".dpapi"))
            })
            .collect()
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn native_errors_expose_only_checked_codes_and_classify_damage() {
        for operation in ["read", "write"] {
            for code in [0, 8, 13, u32::MAX] {
                let error = format!("OS secure store {operation} failed (Win32 error {code})");
                assert_eq!(public_error(&error), Some(error.as_str()));
            }
        }
        for code in ["", "-1", "+13", " 13", "4294967296", "SYNTHETIC_SECRET"] {
            let error = format!("OS secure store read failed (Win32 error {code})");
            assert_eq!(public_error(&error), None);
        }
        assert!(invalid_record(
            "OS secure store read failed (Win32 error 13)"
        ));
        assert!(!invalid_record(
            "OS secure store read failed (Win32 error 8)"
        ));
        assert_eq!(
            public_error("OS secure store read failed (Win32 error 13) SYNTHETIC_SECRET"),
            None
        );
    }
}
