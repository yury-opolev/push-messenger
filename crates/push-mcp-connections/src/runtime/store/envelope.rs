use super::super::diagnostics::Stage;
use super::{files, store_result};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::PathBuf};
use zeroize::Zeroizing;

pub(super) const MAX_FILE: usize = 64 * 1024;
pub(super) const OVERHEAD: usize = 8 + 16 + 16;
pub(super) const MAX_PLAINTEXT: usize = MAX_FILE - OVERHEAD;
// Version 2, algorithm 1: AES-256-GCM, single-use 256-bit key, fixed zero nonce.
const HEADER: &[u8; 8] = b"PUSHCR\x02\x01";
const LEGACY_HEADER: &[u8; 8] = b"PUSHCR\x01\0";

pub(super) trait Keys {
    fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
    fn set(&self, id: &str, value: &[u8]) -> Result<(), String>;
    fn clear(&self, id: &str) -> Result<(), String>;
    fn list(&self, group: Option<&str>) -> Result<Vec<String>, String>;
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
        let file = files::read(&self.path(key))?;
        let group = id(connection(key));
        let Some(mut file) = file else {
            if self.keys.get(&group)?.is_some() {
                return Err("encrypted credential file missing; sign in again".into());
            }
            if files::read(&self.marker(key))?.is_some() {
                return Err("encrypted credential key missing; sign in again".into());
            }
            return self.keys.legacy(key);
        };
        let (_, secret) = store_result(Stage::Decrypt, self.load_key(&group, &file))?;
        if secret.len() != 32 {
            return Err("invalid encrypted credential; sign in again".into());
        }
        let (nonce, offset, header_len) = if &file[..8] == LEGACY_HEADER {
            (
                file[8..20].try_into().expect("checked header length"),
                20,
                8,
            )
        } else {
            ([0; 12], 24, 24)
        };
        let aad = associated_data(key, &file[..header_len]);
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, &secret)
                .map_err(|_| "invalid encrypted credential; sign in again")?,
        );
        let plaintext = store_result(
            Stage::Decrypt,
            cipher
                .open_in_place(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(&aad),
                    &mut file[offset..],
                )
                .map_err(|_| "encrypted credential authentication failed; sign in again".into()),
        )?;
        std::str::from_utf8(plaintext)
            .map(|s| Some(s.to_owned()))
            .map_err(|_| "invalid encrypted credential; sign in again".into())
    }

    pub fn set(&self, key: &str, value: &str) -> Result<(), String> {
        if value.len() > MAX_PLAINTEXT {
            return Err("credential exceeds encrypted file limit".into());
        }
        files::prepare(&self.root)?;
        // Permissions/path must be safe, but damaged content must not prevent reauthentication.
        files::validate_file(&self.path(key))?;
        let rng = SystemRandom::new();
        let mut secret = Zeroizing::new([0u8; 32]);
        let mut key_id = [0u8; 16];
        rng.fill(secret.as_mut())
            .map_err(|_| "credential randomness unavailable")?;
        rng.fill(&mut key_id)
            .map_err(|_| "credential randomness unavailable")?;
        let group = id(connection(key));
        let native_id = versioned_id(&group, &key_id);
        if self.keys.get(&native_id)?.is_some() {
            return Err("credential randomness unavailable".into());
        }
        let mut file = HEADER.to_vec();
        file.extend_from_slice(&key_id);
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, secret.as_ref())
                .map_err(|_| "credential encryption failed")?,
        );
        let mut ciphertext = Zeroizing::new(value.as_bytes().to_vec());
        cipher
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key([0; 12]),
                aead::Aad::from(associated_data(key, &file)),
                &mut *ciphertext,
            )
            .map_err(|_| "credential encryption failed")?;
        file.extend_from_slice(&ciphertext);
        if files::read(&self.marker(key))?.is_none() {
            files::write(&self.marker(key), HEADER)?;
        }
        // Preserve the old file/key until the new key and atomic replacement are durable.
        store_result(Stage::KeyWrite, self.keys.set(&native_id, secret.as_ref()))?;
        store_result(Stage::FileWrite, files::write(&self.path(key), &file))?;
        store_result(Stage::Retire, self.retire(&group))?;
        store_result(Stage::Retire, self.keys.clear_legacy(key))
    }

    pub fn clear(&self, key: &str) -> Result<(), String> {
        files::prepare(&self.root)?;
        if connection(key) == key {
            let group_id = id(key);
            let mut result = self.keys.clear(&group_id);
            match self.keys.list(Some(&group_id)) {
                Ok(keys) => {
                    for key in keys {
                        result = result.and(self.keys.clear(&key));
                    }
                }
                Err(error) => result = result.and(Err(error)),
            }
            match self.keys.legacy(key) {
                Ok(Some(previous)) if previous.starts_with(&format!("{key}/")) => {
                    result = result.and(self.keys.clear_legacy(&previous));
                }
                Ok(_) => {}
                Err(error) => result = result.and(Err(error)),
            }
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
        let key_result = self.retire(&id(connection(key)));
        legacy_result.and(file_result).and(key_result)
    }

    pub fn cleanup(&self) -> Result<(), String> {
        files::prepare(&self.root)?;
        self.cleanup_for(None)
    }

    fn cleanup_for(&self, group: Option<&str>) -> Result<(), String> {
        let mut referenced = BTreeSet::new();
        let mut groups = BTreeSet::new();
        for item in std::fs::read_dir(&self.root)
            .map_err(|_| "encrypted credential directory unavailable")?
        {
            let item = item.map_err(|_| "encrypted credential directory unavailable")?;
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some((hash, extension)) = managed_name(name) else {
                continue;
            };
            if group.is_some_and(|wanted| wanted != hash) {
                continue;
            }
            groups.insert(hash.to_owned());
            if extension.ends_with(".tmp") {
                files::remove(&item.path())?;
            } else if extension == "bin" {
                let reference = files::read(&item.path()).and_then(|file| {
                    file.map(|file| self.load_key(hash, &file).map(|(key, _)| key))
                        .transpose()
                });
                match reference {
                    Ok(Some(key)) => {
                        referenced.insert(key);
                        continue;
                    }
                    Ok(None) => continue,
                    Err(error) if super::invalid_record(&error) => {
                        tracing::warn!("removing malformed encrypted credential during cleanup");
                    }
                    Err(error) => return Err(error),
                }
                // Removing damage must not resurrect an older legacy credential.
                files::write(&self.root.join(format!("{hash}-{hash}.state")), HEADER)?;
                files::remove(&item.path())?;
            }
        }
        for key in self.keys.list(group)? {
            if !referenced.contains(&key) {
                self.keys.clear(&key)?;
            }
        }
        for group in groups {
            if !referenced.contains(&group) {
                self.keys.clear(&group)?;
            }
        }
        Ok(())
    }

    fn load_key(&self, group: &str, file: &[u8]) -> Result<(String, Zeroizing<Vec<u8>>), String> {
        for key in file_keys(group, file)? {
            if let Some(secret) = self.keys.get(&key)? {
                return Ok((key, secret));
            }
        }
        Err("encrypted credential key missing; sign in again".into())
    }

    fn retire(&self, group: &str) -> Result<(), String> {
        self.cleanup_for(Some(group))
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

pub(super) fn managed_name(name: &str) -> Option<(&str, &str)> {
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

pub(super) fn file_keys(group: &str, file: &[u8]) -> Result<Vec<String>, String> {
    if file.len() >= 36 && &file[..8] == LEGACY_HEADER {
        Ok(vec![group.to_owned()])
    } else if file.len() >= OVERHEAD && &file[..8] == HEADER {
        Ok(vec![
            versioned_id(group, &file[8..24]),
            format_versioned_id(group, &file[8..24]),
        ])
    } else {
        Err("invalid encrypted credential; sign in again".into())
    }
}

fn versioned_id(group: &str, key_id: &[u8]) -> String {
    format_versioned_id(&group[..32], key_id)
}

fn format_versioned_id(group: &str, key_id: &[u8]) -> String {
    let suffix: String = key_id.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("v2.{group}.{suffix}")
}

pub(super) fn versioned_group(key: &str) -> Option<&str> {
    let (group, suffix) = key.strip_prefix("v2.")?.split_once('.')?;
    (matches!(group.len(), 32 | 64)
        && suffix.len() == 32
        && group
            .bytes()
            .chain(suffix.bytes())
            .all(|b| b.is_ascii_hexdigit()))
    .then_some(group)
}

pub(super) fn same_group(wanted: &str, candidate: &str) -> bool {
    wanted == candidate || wanted.get(..32) == Some(candidate)
}

fn associated_data(key: &str, header: &[u8]) -> Vec<u8> {
    let mut aad = header.to_vec();
    aad.extend_from_slice(key.as_bytes());
    aad
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub(in crate::runtime::store) struct MemoryKeys {
        values: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
        legacy: Arc<Mutex<BTreeMap<String, String>>>,
        pub(in crate::runtime::store) fail: Arc<std::sync::atomic::AtomicBool>,
        interrupt_set: Arc<std::sync::atomic::AtomicBool>,
        pub(in crate::runtime::store) interrupt_clear: Arc<std::sync::atomic::AtomicBool>,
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
            if self.interrupt_set.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("OS secure store write failed".into());
            }
            Ok(())
        }
        fn clear(&self, id: &str) -> Result<(), String> {
            if self
                .interrupt_clear
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err("OS secure store deletion failed".into());
            }
            self.values.lock().unwrap().remove(id);
            Ok(())
        }
        fn list(&self, group: Option<&str>) -> Result<Vec<String>, String> {
            Ok(self
                .values
                .lock()
                .unwrap()
                .keys()
                .filter(|key| {
                    versioned_group(key)
                        .is_some_and(|g| group.is_none_or(|wanted| same_group(wanted, g)))
                })
                .cloned()
                .collect())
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
    fn envelope_native_names_fit_conservative_windows_budget() {
        let native_id = versioned_id(&id("v2/notes"), &[7; 16]);
        assert_eq!(versioned_group(&native_id).unwrap().len(), 32);
        assert!(format!("{native_id}.{}", super::super::KEY_SERVICE).len() <= 128);
    }

    #[test]
    fn envelope_short_and_old_long_keys_survive_cleanup_and_rotate() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        let group = id("v2/notes");
        for (key, long) in [("v2/notes", true), ("v2/notes/account", false)] {
            store.set(key, "old").unwrap();
            let file = std::fs::read(store.path(key)).unwrap();
            let suffix: String = file[8..24].iter().map(|b| format!("{b:02x}")).collect();
            let source = versioned_id(&group, &file[8..24]);
            let target = format!("v2.{}.{suffix}", if long { &group } else { &group[..32] });
            let mut keys = store.keys.values.lock().unwrap();
            let secret = keys.remove(&source).unwrap();
            keys.insert(target, secret);
        }
        let old_index = format!(
            "v2.{group}.{}",
            std::fs::read(store.path("v2/notes")).unwrap()[8..24]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let orphans = [
            format!("v2.{group}.{}", "ee".repeat(16)),
            format!("v2.{}.{}", &group[..32], "ff".repeat(16)),
        ];
        for orphan in &orphans {
            store.keys.set(orphan, &[7; 32]).unwrap();
        }
        assert_eq!(
            store.get("v2/notes/account").unwrap().as_deref(),
            Some("old")
        );
        store.cleanup().unwrap();
        assert_eq!(store.keys.values.lock().unwrap().len(), 2);
        store.set("v2/notes/account", "new").unwrap();
        assert_eq!(store.get("v2/notes").unwrap().as_deref(), Some("old"));
        assert!(store.keys.values.lock().unwrap().contains_key(&old_index));
        store.set("other", "unrelated").unwrap();
        for orphan in &orphans {
            store.keys.set(orphan, &[7; 32]).unwrap();
        }
        store.clear("v2/notes").unwrap();
        assert_eq!(store.keys.values.lock().unwrap().len(), 1);
        assert_eq!(store.get("other").unwrap().as_deref(), Some("unrelated"));
    }

    #[test]
    fn envelope_each_write_uses_one_new_key_id_and_retires_the_old_key() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store.set("one", "credential").unwrap();
        let first = std::fs::read(store.path("one")).unwrap();
        assert_eq!(first[6], 2);
        let previous = store.keys.values.lock().unwrap().clone();
        store.set("one", "credential").unwrap();
        let second = std::fs::read(store.path("one")).unwrap();
        assert_ne!(&first[8..24], &second[8..24]);
        let current = store.keys.values.lock().unwrap().clone();
        assert_eq!(current.len(), 1);
        assert!(previous.keys().all(|key| !current.contains_key(key)));
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, previous.values().next().unwrap()).unwrap(),
        );
        let mut ciphertext = second[24..].to_vec();
        let mut aad = second[..24].to_vec();
        aad.extend_from_slice(b"one");
        assert!(
            cipher
                .open_in_place(
                    aead::Nonce::assume_unique_for_key([0; 12]),
                    aead::Aad::from(aad),
                    &mut ciphertext,
                )
                .is_err()
        );
        assert_eq!(store.get("one").unwrap().as_deref(), Some("credential"));
    }

    #[test]
    fn envelope_interrupted_key_file_key_order_preserves_a_readable_record() {
        use std::sync::atomic::Ordering::SeqCst;
        for step in [1, 2, 3] {
            let fixture = Fixture::new();
            let store = &fixture.0;
            store.set("one", "old").unwrap();
            store.keys.interrupt_set.store(step == 1, SeqCst);
            store.keys.interrupt_clear.store(step == 2, SeqCst);
            let result = store.set("one", "new");
            if step < 3 {
                assert!(result.is_err(), "save must be interrupted at step {step}");
            } else {
                result.unwrap();
            }
            assert_eq!(
                store.get("one").unwrap().as_deref(),
                Some(if step == 1 { "old" } else { "new" })
            );
            store.keys.interrupt_set.store(false, SeqCst);
            store.keys.interrupt_clear.store(false, SeqCst);
            store.cleanup().unwrap();
            assert_eq!(store.keys.values.lock().unwrap().len(), 1);
            assert_eq!(
                store.get("one").unwrap().as_deref(),
                Some(if step == 1 { "old" } else { "new" })
            );
        }
    }

    #[test]
    fn envelope_missing_versioned_key_does_not_create_a_replacement() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store.set("one", "credential").unwrap();
        let original = std::fs::read(store.path("one")).unwrap();
        assert_eq!(original[6], 2);
        store.keys.values.lock().unwrap().clear();
        assert_eq!(
            store.get("one").unwrap_err(),
            "encrypted credential key missing; sign in again"
        );
        assert!(store.keys.values.lock().unwrap().is_empty());
        assert_eq!(std::fs::read(store.path("one")).unwrap(), original);
    }

    #[test]
    fn envelope_v1_migration_keeps_shared_keys_until_the_last_old_record_is_rewritten() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        files::prepare(&store.root).unwrap();
        let secret = [17; 32];
        let old_header = b"PUSHCR\x01\0";
        store
            .keys
            .values
            .lock()
            .unwrap()
            .insert(id("v2/notes"), secret.to_vec());
        for key in ["v2/notes", "v2/notes/account"] {
            let cipher =
                aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &secret).unwrap());
            let nonce = if key == "v2/notes" { [1; 12] } else { [2; 12] };
            let mut aad = old_header.to_vec();
            aad.extend_from_slice(key.as_bytes());
            let mut value = b"old".to_vec();
            cipher
                .seal_in_place_append_tag(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(aad),
                    &mut value,
                )
                .unwrap();
            let mut file = old_header.to_vec();
            file.extend_from_slice(&nonce);
            file.extend_from_slice(&value);
            files::write(&store.path(key), &file).unwrap();
            assert_eq!(store.get(key).unwrap().as_deref(), Some("old"));
        }
        store.set("v2/notes/account", "new").unwrap();
        assert_eq!(std::fs::read(store.path("v2/notes/account")).unwrap()[6], 2);
        assert_eq!(store.get("v2/notes").unwrap().as_deref(), Some("old"));
        assert!(
            store
                .keys
                .values
                .lock()
                .unwrap()
                .contains_key(&id("v2/notes"))
        );
        store.set("v2/notes", "new index").unwrap();
        assert!(
            !store
                .keys
                .values
                .lock()
                .unwrap()
                .contains_key(&id("v2/notes"))
        );
        assert_eq!(store.keys.values.lock().unwrap().len(), 2);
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
    fn envelope_rewrites_with_fresh_key_id_and_removes_file_key_and_legacy() {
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
        assert_ne!(&first[8..24], &second[8..24]);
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
        assert!(!store.path("orphan").exists());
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
    fn envelope_connection_removes_every_key_without_trusting_the_index() {
        let fixture = Fixture::new();
        let store = &fixture.0;
        store.set("v2/notes/account-a", "credential").unwrap();
        store.set("v2/notes", "v2/notes/account-a").unwrap();
        assert_eq!(
            store.get("v2/notes/account-a").unwrap().as_deref(),
            Some("credential")
        );
        assert_eq!(store.keys.values.lock().unwrap().len(), 2);
        store.set("v2/other", "other credential").unwrap();
        std::fs::write(store.path("v2/notes"), b"broken index").unwrap();
        store.clear("v2/notes").unwrap();
        assert!(!store.path("v2/notes/account-a").exists());
        assert!(!store.path("v2/notes").exists());
        assert_eq!(store.keys.values.lock().unwrap().len(), 1);
        assert_eq!(
            store.get("v2/other").unwrap().as_deref(),
            Some("other credential")
        );
    }

    #[test]
    fn envelope_cleanup_discovers_first_write_orphan_keys_without_a_credential_file() {
        use std::sync::atomic::Ordering::SeqCst;
        let fixture = Fixture::new();
        let store = &fixture.0;
        store
            .keys
            .legacy
            .lock()
            .unwrap()
            .insert("one".into(), "legacy".into());
        store.keys.interrupt_set.store(true, SeqCst);
        assert!(store.set("one", "new").is_err());
        assert!(!store.path("one").exists());
        assert_eq!(store.keys.values.lock().unwrap().len(), 1);
        store.keys.interrupt_set.store(false, SeqCst);
        store.cleanup().unwrap();
        assert!(store.keys.values.lock().unwrap().is_empty());
        assert!(store.get("one").is_err());
    }

    #[test]
    fn envelope_malformed_startup_record_does_not_disable_other_connections() {
        for damaged in [b"broken".to_vec(), vec![0; MAX_FILE + 1]] {
            let fixture = Fixture::new();
            let store = &fixture.0;
            store.set("v2/bad", "bad credential").unwrap();
            store.set("v2/good", "good credential").unwrap();
            std::fs::write(store.path("v2/bad"), damaged).unwrap();
            store.cleanup().unwrap();
            assert_eq!(
                store.get("v2/good").unwrap().as_deref(),
                Some("good credential")
            );
            assert!(store.get("v2/bad").is_err());
            assert_eq!(store.keys.values.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn envelope_signin_replaces_malformed_account_with_a_fresh_key() {
        for damaged in [b"broken".to_vec(), vec![0; MAX_FILE + 1]] {
            let fixture = Fixture::new();
            let store = &fixture.0;
            store.set("v2/notes/account", "old").unwrap();
            store.set("v2/notes", "v2/notes/account").unwrap();
            let before = store.keys.values.lock().unwrap().clone();
            std::fs::write(store.path("v2/notes/account"), damaged).unwrap();
            store.set("v2/notes/account", "new").unwrap();
            assert_eq!(
                store.get("v2/notes/account").unwrap().as_deref(),
                Some("new")
            );
            assert_eq!(
                store.get("v2/notes").unwrap().as_deref(),
                Some("v2/notes/account")
            );
            let after = store.keys.values.lock().unwrap();
            assert_eq!(after.len(), 2);
            assert_eq!(
                after.keys().filter(|id| before.contains_key(*id)).count(),
                1
            );
        }
    }
}
