use super::{envelope, files};
use envelope::Keys;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zeroize::Zeroizing;

pub(super) trait Protection {
    fn protect(&self, id: &str, value: &[u8]) -> Result<Vec<u8>, String>;
    fn unprotect(&self, id: &str, value: &[u8]) -> Result<Zeroizing<Vec<u8>>, String>;
}

pub(super) struct ProtectedKeys<K, P> {
    root: PathBuf,
    pub(super) legacy: K,
    protection: P,
    retiring: Mutex<BTreeSet<String>>,
}

impl<K: Keys, P: Protection> ProtectedKeys<K, P> {
    pub(super) fn new(root: PathBuf, legacy: K, protection: P) -> Self {
        Self {
            root,
            legacy,
            protection,
            retiring: Mutex::default(),
        }
    }

    fn path(&self, id: &str) -> Result<PathBuf, String> {
        if valid_id(id) {
            Ok(self.root.join(format!("key-{id}.dpapi")))
        } else {
            Err("invalid encrypted credential; sign in again".into())
        }
    }

    fn reference(&self, path: &Path, group: Option<&str>) -> Result<Vec<String>, String> {
        let Some((hash, extension)) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(envelope::managed_name)
        else {
            return Ok(Vec::new());
        };
        if extension != "bin" || group.is_some_and(|wanted| !envelope::same_group(hash, wanted)) {
            return Ok(Vec::new());
        }
        let Some(file) = read_reference(path)? else {
            return Ok(Vec::new());
        };
        match envelope::file_keys(hash, &file) {
            Ok(keys) => Ok(keys),
            Err(error) if super::invalid_record(&error) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    fn references(&self, group: Option<&str>) -> Result<BTreeSet<String>, String> {
        let mut keys = BTreeSet::new();
        for item in directory(&self.root)? {
            let item = item.map_err(|_| "encrypted credential directory unavailable")?;
            keys.extend(self.reference(&item.path(), group)?);
        }
        Ok(keys)
    }

    fn stored_keys(&self, group: Option<&str>) -> Result<BTreeSet<String>, String> {
        let mut keys = BTreeSet::new();
        for item in directory(&self.root)? {
            let item = item.map_err(|_| "encrypted credential directory unavailable")?;
            let name = item.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_prefix("key-"))
                .and_then(|name| name.strip_suffix(".dpapi"))
            else {
                continue;
            };
            if valid_id(id) && in_group(id, group) {
                files::validate_file(&item.path())?;
                keys.insert(id.to_owned());
            }
        }
        Ok(keys)
    }
}

impl<K: Keys, P: Protection> Keys for ProtectedKeys<K, P> {
    fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        files::prepare(&self.root)?;
        match files::read(&self.path(id)?)? {
            Some(value) => self.protection.unprotect(id, &value).map(Some),
            None => self.legacy.get(id),
        }
    }

    fn set(&self, id: &str, value: &[u8]) -> Result<(), String> {
        files::prepare(&self.root)?;
        let path = self.path(id)?;
        let group = envelope::versioned_group(id).unwrap_or(id);
        let previous = self.references(Some(group))?;
        let protected = self.protection.protect(id, value)?;
        files::write(&path, &protected)?;
        // The envelope overwrites its record next. Keep only its former key IDs so
        // retirement can delete old native keys without enumerating other services.
        super::super::lock(&self.retiring).extend(previous);
        Ok(())
    }

    fn clear(&self, id: &str) -> Result<(), String> {
        files::prepare(&self.root)?;
        files::remove(&self.path(id)?)?;
        self.legacy.clear(id)?;
        super::super::lock(&self.retiring).remove(id);
        Ok(())
    }

    fn list(&self, group: Option<&str>) -> Result<Vec<String>, String> {
        files::prepare(&self.root)?;
        let mut keys = self.stored_keys(group)?;
        let mut candidates = self.references(group)?;
        candidates.extend(
            super::super::lock(&self.retiring)
                .iter()
                .filter(|id| in_group(id, group))
                .cloned(),
        );
        for id in candidates {
            if !keys.contains(&id) {
                if self.legacy.get(&id)?.is_some() {
                    keys.insert(id);
                } else {
                    super::super::lock(&self.retiring).remove(&id);
                }
            }
        }
        Ok(keys.into_iter().collect())
    }

    fn legacy(&self, key: &str) -> Result<Option<String>, String> {
        self.legacy.legacy(key)
    }

    fn clear_legacy(&self, key: &str) -> Result<(), String> {
        self.legacy.clear_legacy(key)
    }
}

fn valid_id(id: &str) -> bool {
    envelope::versioned_group(id).is_some()
        || (id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn in_group(id: &str, group: Option<&str>) -> bool {
    group.is_none_or(|wanted| {
        id == wanted
            || envelope::versioned_group(id)
                .is_some_and(|candidate| envelope::same_group(wanted, candidate))
    })
}

fn directory(root: &Path) -> Result<std::fs::ReadDir, String> {
    std::fs::read_dir(root).map_err(|_| "encrypted credential directory unavailable".into())
}

fn read_reference(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    match files::read(path) {
        Ok(file) => Ok(file),
        Err(error) if super::invalid_record(&error) => {
            tracing::warn!("ignoring a damaged credential reference before replacement");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "protected_tests.rs"]
mod tests;
