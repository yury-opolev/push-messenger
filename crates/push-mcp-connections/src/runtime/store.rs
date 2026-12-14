use super::TokenStore;
use zeroize::Zeroizing;

/// Native Credential Manager / Keychain / Secret Service. No plaintext fallback.
pub struct SecureStore;

#[async_trait::async_trait]
impl TokenStore for SecureStore {
    async fn get(&self, key: &str) -> Result<Option<String>, String> {
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || {
            let e = entry(&key)?;
            match e.get_password() {
                Ok(v) => Ok(Some(v)),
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
