use super::*;
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[derive(Clone, Default)]
struct Legacy {
    values: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    writes: Arc<AtomicUsize>,
    forbid_writes: Arc<AtomicBool>,
    forbid_enumeration: Arc<AtomicBool>,
}

impl Keys for Legacy {
    fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Ok(super::super::super::lock(&self.values)
            .get(id)
            .cloned()
            .map(Zeroizing::new))
    }
    fn set(&self, id: &str, value: &[u8]) -> Result<(), String> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.forbid_writes.load(Ordering::SeqCst) {
            return Err("OS secure store write failed (Win32 error 8)".into());
        }
        super::super::super::lock(&self.values).insert(id.into(), value.into());
        Ok(())
    }
    fn clear(&self, id: &str) -> Result<(), String> {
        super::super::super::lock(&self.values).remove(id);
        Ok(())
    }
    fn list(&self, group: Option<&str>) -> Result<Vec<String>, String> {
        if self.forbid_enumeration.load(Ordering::SeqCst) {
            return Err("legacy enumeration must never run".into());
        }
        Ok(super::super::super::lock(&self.values)
            .keys()
            .filter(|id| in_group(id, group))
            .cloned()
            .collect())
    }
    fn legacy(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn clear_legacy(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Codec {
    fail: Arc<AtomicBool>,
}

impl Protection for Codec {
    fn protect(&self, id: &str, value: &[u8]) -> Result<Vec<u8>, String> {
        if self.fail.load(Ordering::SeqCst) {
            return Err("OS secure store write failed".into());
        }
        let mut bytes = envelope::id(id).into_bytes();
        bytes.extend(value.iter().map(|byte| byte ^ 0xa5));
        Ok(bytes)
    }
    fn unprotect(&self, id: &str, value: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        if !value.starts_with(envelope::id(id).as_bytes()) {
            return Err("encrypted credential authentication failed; sign in again".into());
        }
        Ok(Zeroizing::new(
            value[64..].iter().map(|byte| byte ^ 0xa5).collect(),
        ))
    }
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "push-protected-{}",
            oauth2::CsrfToken::new_random().secret()
        ));
        assert!(!root.exists());
        files::prepare(&root).unwrap();
        Self(root)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn id(connection: &str, suffix: &str) -> String {
    format!(
        "v2.{}.{}",
        &envelope::id(connection)[..32],
        suffix.repeat(32)
    )
}

#[test]
fn files_work_when_legacy_writes_and_enumeration_are_unavailable() {
    let root = Directory::new();
    let legacy = Legacy::default();
    legacy.forbid_writes.store(true, Ordering::SeqCst);
    legacy.forbid_enumeration.store(true, Ordering::SeqCst);
    let keys = ProtectedKeys::new(root.0.clone(), legacy.clone(), Codec::default());
    let id = id("profile", "1");
    let secret: Vec<u8> = (0..32).collect();
    keys.set(&id, &secret).unwrap();
    assert_eq!(keys.get(&id).unwrap().unwrap().as_slice(), secret);
    assert_eq!(
        keys.list(None).unwrap().as_slice(),
        std::slice::from_ref(&id)
    );
    assert!(files::validate_file(&keys.path(&id).unwrap()).unwrap());
    assert_eq!(legacy.writes.load(Ordering::SeqCst), 0);
    keys.clear(&id).unwrap();
    assert!(keys.get(&id).unwrap().is_none());
}

#[test]
fn legacy_key_is_retired_only_after_durable_resave() {
    let root = Directory::new();
    let legacy = Legacy::default();
    let previous = envelope::Envelope {
        root: root.0.clone(),
        keys: legacy.clone(),
    };
    previous.set("profile", "SYNTHETIC_REFRESH_BEFORE").unwrap();
    assert_eq!(super::super::super::lock(&legacy.values).len(), 1);
    legacy.forbid_writes.store(true, Ordering::SeqCst);
    legacy.forbid_enumeration.store(true, Ordering::SeqCst);
    let current = envelope::Envelope {
        root: root.0.clone(),
        keys: ProtectedKeys::new(root.0.clone(), legacy.clone(), Codec::default()),
    };
    assert_eq!(
        current.get("profile").unwrap().as_deref(),
        Some("SYNTHETIC_REFRESH_BEFORE")
    );
    current.set("profile", "SYNTHETIC_REFRESH_AFTER").unwrap();
    assert!(super::super::super::lock(&legacy.values).is_empty());
    assert_eq!(current.keys.list(None).unwrap().len(), 1);
    assert_eq!(
        current.get("profile").unwrap().as_deref(),
        Some("SYNTHETIC_REFRESH_AFTER")
    );
}

#[test]
fn listing_contains_only_real_keys_in_the_requested_group() {
    let root = Directory::new();
    let keys = ProtectedKeys::new(root.0.clone(), Legacy::default(), Codec::default());
    let current = envelope::Envelope {
        root: root.0.clone(),
        keys,
    };
    current.set("profile-a", "SYNTHETIC_REFRESH").unwrap();
    let orphan = id("profile-a", "e");
    let other = id("profile-b", "f");
    current.keys.set(&orphan, &[7; 32]).unwrap();
    current.keys.set(&other, &[8; 32]).unwrap();
    let group = envelope::id("profile-a");
    let listed = current.keys.list(Some(&group)).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.contains(&orphan) && !listed.contains(&other));
    current.cleanup().unwrap();
    assert!(current.keys.get(&orphan).unwrap().is_none());
    assert!(current.keys.get(&other).unwrap().is_none());
    assert_eq!(
        current.get("profile-a").unwrap().as_deref(),
        Some("SYNTHETIC_REFRESH")
    );
}

#[test]
fn corrupt_record_does_not_block_new_credentials() {
    let root = Directory::new();
    let legacy = Legacy::default();
    let previous = envelope::Envelope {
        root: root.0.clone(),
        keys: legacy.clone(),
    };
    previous.set("profile", "SYNTHETIC_REFRESH_BEFORE").unwrap();
    std::fs::write(previous.path("profile"), vec![0; envelope::MAX_FILE + 1]).unwrap();
    legacy.forbid_writes.store(true, Ordering::SeqCst);
    legacy.forbid_enumeration.store(true, Ordering::SeqCst);
    let current = envelope::Envelope {
        root: root.0.clone(),
        keys: ProtectedKeys::new(root.0.clone(), legacy, Codec::default()),
    };
    current.set("profile", "SYNTHETIC_REFRESH_AFTER").unwrap();
    assert_eq!(
        current.get("profile").unwrap().as_deref(),
        Some("SYNTHETIC_REFRESH_AFTER")
    );
}

#[test]
fn wrong_binding_cannot_fall_back_to_a_legacy_key() {
    let root = Directory::new();
    let legacy = Legacy::default();
    let keys = ProtectedKeys::new(root.0.clone(), legacy.clone(), Codec::default());
    let first = id("profile-a", "a");
    let second = id("profile-b", "b");
    keys.set(&first, &[1; 32]).unwrap();
    keys.set(&second, &[2; 32]).unwrap();
    super::super::super::lock(&legacy.values).insert(second.clone(), vec![2; 32]);
    std::fs::copy(keys.path(&first).unwrap(), keys.path(&second).unwrap()).unwrap();
    assert!(keys.get(&second).is_err());
    assert!(keys.set("../escape", &[3; 32]).is_err());
}

#[test]
fn failed_protection_keeps_the_previous_credential_and_key() {
    let root = Directory::new();
    let codec = Codec::default();
    let current = envelope::Envelope {
        root: root.0.clone(),
        keys: ProtectedKeys::new(root.0.clone(), Legacy::default(), codec.clone()),
    };
    current.set("profile", "SYNTHETIC_REFRESH_BEFORE").unwrap();
    codec.fail.store(true, Ordering::SeqCst);
    assert!(current.set("profile", "SYNTHETIC_REFRESH_AFTER").is_err());
    assert_eq!(
        current.get("profile").unwrap().as_deref(),
        Some("SYNTHETIC_REFRESH_BEFORE")
    );
    assert_eq!(current.keys.list(None).unwrap().len(), 1);
}
