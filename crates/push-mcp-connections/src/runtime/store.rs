use super::TokenStore;
use zeroize::Zeroizing;
mod envelope;
mod files;
mod native_list;
#[cfg(windows)]
mod windows;

/// AES-256-GCM files with keys in Credential Manager / Keychain / Secret Service.
pub struct SecureStore;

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

fn native() -> Result<envelope::Envelope<NativeKeys>, String> {
    Ok(envelope::Envelope {
        root: files::root()?,
        keys: NativeKeys::default(),
    })
}

pub(super) fn public_error(error: &str) -> Option<&str> {
    if error
        .strip_prefix("OS secure store write failed (Win32 error ")
        .and_then(|code| code.strip_suffix(')'))
        .is_some_and(|code| code.bytes().all(|b| b.is_ascii_digit()) && code.parse::<u32>().is_ok())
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
    )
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
    inner: envelope::Envelope<NativeKeys>,
    connection: String,
}

#[cfg(all(test, windows))]
impl SyntheticStore {
    pub fn new(connection: String) -> Self {
        let isolation = oauth2::CsrfToken::new_random();
        Self {
            inner: envelope::Envelope {
                root: files::root()
                    .unwrap()
                    .join(format!("synthetic-{}", isolation.secret())),
                keys: NativeKeys {
                    // Production cleanup must never enumerate an isolated fixture's keys.
                    service: format!("{KEY_SERVICE}.synthetic-{}", &isolation.secret()[..16]),
                    group: Some(envelope::id(&connection)),
                },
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
