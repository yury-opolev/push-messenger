use super::files;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use zeroize::Zeroizing;

pub(super) const MAX_FILE: usize = 64 * 1024;
pub(super) const OVERHEAD: usize = 8 + 12 + 16;
pub(super) const MAX_PLAINTEXT: usize = MAX_FILE - OVERHEAD;
const HEADER: &[u8; 8] = b"PUSHCR\x01\0";

pub(super) trait Keys {
    fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
    fn set(&self, id: &str, value: &[u8]) -> Result<(), String>;
    fn clear(&self, id: &str) -> Result<(), String>;
    fn legacy(&self, key: &str) -> Result<Option<String>, String>;
    fn clear_legacy(&self, key: &str) -> Result<(), String>;
}

pub(super) struct Envelope<K> {
    pub root: PathBuf,
    pub keys: K,
}

impl<K: Keys> Envelope<K> {
    pub fn get(&self, key: &str) -> Result<Option<String>, String> {
        files::prepare(&self.root)?;
        let secret = self.keys.get(&id(connection(key)))?;
        let file = files::read(&self.path(key))?;
        let Some(secret) = secret else {
            if file.is_some() || files::read(&self.marker(key))?.is_some() {
                return Err("encrypted credential key missing; sign in again".into());
            }
            return self.keys.legacy(key);
        };
        let mut file = file.ok_or("encrypted credential file missing; sign in again")?;
        if secret.len() != 32 || file.len() < OVERHEAD || &file[..8] != HEADER {
            return Err("invalid encrypted credential; sign in again".into());
        }
        let nonce: [u8; 12] = file[8..20].try_into().expect("checked header length");
        let aad = associated_data(key);
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, &secret)
                .map_err(|_| "invalid encrypted credential; sign in again")?,
        );
        let plaintext = cipher
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(&aad),
                &mut file[20..],
            )
            .map_err(|_| "encrypted credential authentication failed; sign in again")?;
        std::str::from_utf8(plaintext)
            .map(|s| Some(s.to_owned()))
            .map_err(|_| "invalid encrypted credential; sign in again".into())
    }

    pub fn set(&self, key: &str, value: &str) -> Result<(), String> {
        if value.len() > MAX_PLAINTEXT {
            return Err("credential exceeds encrypted file limit".into());
        }
        files::prepare(&self.root)?;
        let existing = self.keys.get(&id(connection(key)))?;
        let new_key = existing.is_none();
        let mut secret = existing.unwrap_or_else(|| Zeroizing::new(vec![0u8; 32]));
        if secret.len() != 32 {
            return Err("invalid encrypted credential; sign in again".into());
        }
        let mut nonce = [0u8; 12];
        let rng = SystemRandom::new();
        if new_key {
            rng.fill(&mut secret)
                .map_err(|_| "credential randomness unavailable")?;
        }
        rng.fill(&mut nonce)
            .map_err(|_| "credential randomness unavailable")?;
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, secret.as_ref())
                .map_err(|_| "credential encryption failed")?,
        );
        let mut ciphertext = Zeroizing::new(value.as_bytes().to_vec());
        cipher
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(associated_data(key)),
                &mut *ciphertext,
            )
            .map_err(|_| "credential encryption failed")?;
        let mut file = Vec::with_capacity(20 + ciphertext.len());
        file.extend_from_slice(HEADER);
        file.extend_from_slice(&nonce);
        file.extend_from_slice(&ciphertext);
        // Retain a non-secret migration marker so orphan cleanup cannot resurrect
        // a legacy credential after a crash between the file and first key write.
        if files::read(&self.marker(key))?.is_none() {
            files::write(&self.marker(key), HEADER)?;
        }
        // On first use the file precedes its key, so an interrupted save fails closed.
        files::write(&self.path(key), &file)?;
        if new_key {
            self.keys.set(&id(connection(key)), &secret)?;
        }
        self.keys.clear_legacy(key)
    }

    pub fn clear(&self, key: &str) -> Result<(), String> {
        files::prepare(&self.root)?;
        if connection(key) == key {
            // Revoke first, then remove every account file without trusting the index.
            let mut result = self.keys.clear(&id(key));
            match self.keys.legacy(key) {
                Ok(Some(previous)) if previous.starts_with(&format!("{key}/")) => {
                    result = result.and(self.keys.clear_legacy(&previous));
                }
                Ok(_) => {}
                Err(error) => result = result.and(Err(error)),
            }
            let group_id = id(key);
            for item in std::fs::read_dir(&self.root)
                .map_err(|_| "encrypted credential directory unavailable")?
            {
                let item = item.map_err(|_| "encrypted credential directory unavailable")?;
                if managed_name(&item.file_name().to_string_lossy())
                    .is_some_and(|(group, extension)| group == group_id && extension != "state")
                {
                    result = result.and(files::remove(&item.path()));
                }
            }
            result = result.and(self.keys.clear_legacy(key));
            result?;
            return files::remove(&self.marker(key));
        }
        let legacy_result = self.keys.clear_legacy(key);
        let file_result = files::remove(&self.path(key));
        legacy_result.and(file_result)
    }

    pub fn cleanup(&self) -> Result<(), String> {
        files::prepare(&self.root)?;
        for item in std::fs::read_dir(&self.root)
            .map_err(|_| "encrypted credential directory unavailable")?
        {
            let item = item.map_err(|_| "encrypted credential directory unavailable")?;
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some((hash, extension)) = managed_name(name) else {
                continue;
            };
            if extension.ends_with(".tmp") || (extension == "bin" && self.keys.get(hash)?.is_none())
            {
                files::remove(&item.path())?;
            }
        }
        Ok(())
    }

    pub(super) fn path(&self, key: &str) -> PathBuf {
        self.root
            .join(format!("{}-{}.bin", id(connection(key)), id(key)))
    }

    fn marker(&self, key: &str) -> PathBuf {
        self.path(connection(key)).with_extension("state")
    }
}

fn connection(key: &str) -> &str {
    key.strip_prefix("v2/")
        .and_then(|tail| tail.find('/').map(|at| &key[..3 + at]))
        .unwrap_or(key)
}

fn managed_name(name: &str) -> Option<(&str, &str)> {
    let (stem, extension) = name.split_once('.')?;
    let (group, record) = stem.split_once('-')?;
    if [group, record]
        .iter()
        .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        && (extension == "bin" || extension == "state" || extension.ends_with(".tmp"))
    {
        Some((group, extension))
    } else {
        None
    }
}

pub(super) fn id(key: &str) -> String {
    format!("{:x}", Sha256::digest(key.as_bytes()))
}

fn associated_data(key: &str) -> Vec<u8> {
    let mut aad = HEADER.to_vec();
    aad.extend_from_slice(key.as_bytes());
    aad
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryKeys {
        values: Mutex<BTreeMap<String, Vec<u8>>>,
        legacy: Mutex<BTreeMap<String, String>>,
        fail: std::sync::atomic::AtomicBool,
    }

    impl Keys for MemoryKeys {
        fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
            Ok(self
                .values
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .map(Zeroizing::new))
        }
        fn set(&self, id: &str, value: &[u8]) -> Result<(), String> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("OS secure store write failed".into());
            }
            self.values.lock().unwrap().insert(id.into(), value.into());
            Ok(())
        }
        fn clear(&self, id: &str) -> Result<(), String> {
            self.values.lock().unwrap().remove(id);
            Ok(())
        }
        fn legacy(&self, key: &str) -> Result<Option<String>, String> {
            Ok(self.legacy.lock().unwrap().get(key).cloned())
        }
        fn clear_legacy(&self, key: &str) -> Result<(), String> {
            self.legacy.lock().unwrap().remove(key);
            Ok(())
        }
    }

    struct Fixture(Envelope<MemoryKeys>);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "push-envelope-{}-{}",
                std::process::id(),
                oauth2::CsrfToken::new_random().secret()
            ));
            Self(Envelope {
                root,
                keys: MemoryKeys::default(),
            })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.root.exists() {
                std::fs::remove_dir_all(&self.0.root).unwrap();
            }
        }
    }

    #[test]
    fn envelope_round_trips_large_credentials_without_plaintext_or_large_native_entries() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        for size in [2048, 4096, 16384, MAX_PLAINTEXT] {
            let marker = "SYNTHETIC_REFRESH_TOKEN";
            let value = format!("{marker}{}", "x".repeat(size - marker.len()));
            store.set("v2/notes/account", &value).unwrap();
            assert_eq!(
                store.get("v2/notes/account").unwrap().as_deref(),
                Some(value.as_str())
            );
            let file = std::fs::read(store.path("v2/notes/account")).unwrap();
            assert!(file.len() <= MAX_FILE);
            assert!(!file.windows(marker.len()).any(|s| s == marker.as_bytes()));
            assert!(
                store
                    .keys
                    .values
                    .lock()
                    .unwrap()
                    .values()
                    .all(|key| key.len() == 32)
            );
        }
        let before = store.get("v2/notes/account").unwrap();
        assert_eq!(
            store
                .set("v2/notes/account", &"x".repeat(MAX_PLAINTEXT + 1))
                .unwrap_err(),
            "credential exceeds encrypted file limit"
        );
        assert_eq!(store.get("v2/notes/account").unwrap(), before);
    }

    #[test]
    fn envelope_authenticates_ciphertext_header_connection_and_key() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store.set("one", "SYNTHETIC_REFRESH_TOKEN").unwrap();
        store.set("two", "SYNTHETIC_REFRESH_TOKEN").unwrap();
        let original = std::fs::read(store.path("one")).unwrap();
        for index in [0, 7, 8, original.len() - 1] {
            let mut corrupted = original.clone();
            corrupted[index] ^= 1;
            std::fs::write(store.path("one"), &corrupted).unwrap();
            assert!(store.get("one").is_err());
        }
        std::fs::write(store.path("one"), &original).unwrap();
        std::fs::write(store.path("two"), &original).unwrap();
        assert!(store.get("two").is_err());
        for value in store.keys.values.lock().unwrap().values_mut() {
            value.fill(7);
        }
        assert!(store.get("one").is_err());
    }

    #[test]
    fn envelope_rewrites_with_fresh_nonce_and_removes_file_key_and_legacy() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store
            .keys
            .legacy
            .lock()
            .unwrap()
            .insert("one".into(), "legacy".into());
        assert_eq!(store.get("one").unwrap().as_deref(), Some("legacy"));
        assert!(!store.path("one").exists());
        store.set("one", "refreshed").unwrap();
        assert!(store.keys.legacy.lock().unwrap().is_empty());
        let first = std::fs::read(store.path("one")).unwrap();
        store.set("one", "refreshed").unwrap();
        let second = std::fs::read(store.path("one")).unwrap();
        assert_ne!(&first[8..20], &second[8..20]);
        assert_eq!(store.get("one").unwrap().as_deref(), Some("refreshed"));
        store.clear("one").unwrap();
        assert!(!store.path("one").exists());
        assert!(store.keys.values.lock().unwrap().is_empty());
        assert!(store.get("one").unwrap().is_none());
        store.clear("one").unwrap();
    }

    #[test]
    fn envelope_missing_partial_oversized_and_crash_interrupted_files_fail_closed() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store.set("one", "old").unwrap();
        store.keys.values.lock().unwrap().clear();
        store
            .keys
            .fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            store.set("one", "new").unwrap_err(),
            "OS secure store write failed"
        );
        assert!(store.get("one").is_err());
        store
            .keys
            .fail
            .store(false, std::sync::atomic::Ordering::SeqCst);
        store.set("one", "new").unwrap();
        let file = std::fs::read(store.path("one")).unwrap();
        for len in [0, 7, 20, file.len() - 1] {
            std::fs::write(store.path("one"), &file[..len]).unwrap();
            assert!(store.get("one").is_err());
        }
        std::fs::write(store.path("one"), vec![0; MAX_FILE + 1]).unwrap();
        assert!(store.get("one").is_err());
        std::fs::remove_file(store.path("one")).unwrap();
        assert!(store.get("one").is_err());
        store.clear("one").unwrap();
        store
            .keys
            .fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
        store
            .keys
            .legacy
            .lock()
            .unwrap()
            .insert("orphan".into(), "old legacy".into());
        assert!(store.set("orphan", "new").is_err());
        assert!(store.get("orphan").is_err());
        assert!(store.path("orphan").exists());
        store.cleanup().unwrap();
        assert!(!store.path("orphan").exists());
        assert!(store.get("orphan").is_err());
    }

    #[test]
    fn envelope_cleanup_preserves_live_files_and_does_not_follow_links() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store.set("live", "secret").unwrap();
        let unrelated = store.root.join("unrelated.txt");
        std::fs::write(&unrelated, "leave me").unwrap();
        store.cleanup().unwrap();
        assert_eq!(store.get("live").unwrap().as_deref(), Some("secret"));
        assert!(unrelated.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
            assert_eq!(
                std::fs::metadata(&store.root).unwrap().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(store.path("live")).unwrap().mode() & 0o777,
                0o600
            );
            let link = store.path("link");
            symlink(&unrelated, &link).unwrap();
            assert!(store.get("link").is_err());
            assert!(store.set("link", "overwrite").is_err());
            assert_eq!(std::fs::read_to_string(&unrelated).unwrap(), "leave me");
            std::fs::set_permissions(&store.root, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(store.get("live").is_err());
        }
    }

    #[test]
    fn envelope_connection_shares_one_key_and_removes_unreadable_account_records() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store.set("v2/notes/account-a", "credential").unwrap();
        store.set("v2/notes", "v2/notes/account-a").unwrap();
        assert_eq!(
            store.get("v2/notes/account-a").unwrap().as_deref(),
            Some("credential")
        );
        assert_eq!(store.keys.values.lock().unwrap().len(), 1);
        std::fs::write(store.path("v2/notes"), b"broken index").unwrap();
        store.clear("v2/notes").unwrap();
        assert!(!store.path("v2/notes/account-a").exists());
        assert!(!store.path("v2/notes").exists());
        assert!(store.keys.values.lock().unwrap().is_empty());
    }
}
