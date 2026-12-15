use super::TokenStore;
use zeroize::Zeroizing;
#[cfg(windows)]
mod windows;

/// Native Credential Manager / Keychain / Secret Service. No plaintext fallback.
pub struct SecureStore;

#[async_trait::async_trait]
impl TokenStore for SecureStore {
    async fn get(&self, key: &str) -> Result<Option<String>, String> {
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || {
            let e = entry(&key)?;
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
                Ok(v) => v.map(Some),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(_) => Err("OS secure store unavailable".into()),
            }
        })
        .await
        .map_err(|_| "OS secure store unavailable")?
    }

    async fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let key = key.to_owned();
        let value = Zeroizing::new(value.to_owned());
        tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            return windows::set(&key, &value);
            #[cfg(not(windows))]
            entry(&key)?
                .set_password(&value)
                .map_err(|_| "OS secure store write failed".into())
        })
        .await
        .map_err(|_| "OS secure store unavailable")?
    }

    async fn clear(&self, key: &str) -> Result<(), String> {
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || match entry(&key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err("OS secure store deletion failed".into()),
        })
        .await
        .map_err(|_| "OS secure store unavailable")?
    }
}

fn entry(key: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("push-agent-tray.mcp", key)
        .map_err(|_| "OS secure store unavailable".into())
}
