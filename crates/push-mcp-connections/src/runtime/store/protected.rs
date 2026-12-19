use super::{envelope, files};
use envelope::Keys;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

pub(super) trait Protection {
    fn protect(&self, id: &str, value: &[u8]) -> Result<Vec<u8>, String>;
    fn unprotect(&self, id: &str, value: &[u8]) -> Result<Zeroizing<Vec<u8>>, String>;
}

pub(super) struct ProtectedKeys<K, P> {
    root: PathBuf,
    pub(super) legacy: K,
    protection: P,
}

impl<K: Keys, P: Protection> ProtectedKeys<K, P> {
    pub(super) fn new(root: PathBuf, legacy: K, protection: P) -> Self {
        Self {
            root,
            legacy,
            protection,
        }
    }

    fn path(&self, id: &str) -> Result<PathBuf, String> {
        if valid_id(id) {
            Ok(self.root.join(format!("key-{id}.dpapi")))
        } else {
            Err("invalid encrypted credential; sign in again".into())
        }
    }

    fn retirement_path(&self, id: &str) -> Result<PathBuf, String> {
        Ok(self.path(id)?.with_extension("retiring"))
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

    fn stored_keys(
        &self,
        group: Option<&str>,
        extension: &str,
    ) -> Result<BTreeSet<String>, String> {
        let mut keys = BTreeSet::new();
        for item in directory(&self.root)? {
            let item = item.map_err(|_| "encrypted credential directory unavailable")?;
            let name = item.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_prefix("key-"))
                .and_then(|name| name.strip_suffix(extension))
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
        // Persist targeted IDs before the envelope can replace its last reference.
        // Separate private markers avoid a shared journal's read/modify/write race.
        for previous_id in previous {
            files::write(&self.retirement_path(&previous_id)?, &[])?;
        }
        files::write(&path, &protected)?;
        Ok(())
    }

    fn clear(&self, id: &str) -> Result<(), String> {
        files::prepare(&self.root)?;
        files::remove(&self.path(id)?)?;
        self.legacy.clear(id)?;
        if !self.references(None)?.contains(id) {
            files::remove(&self.retirement_path(id)?)?;
        }
        Ok(())
    }

    fn list(&self, group: Option<&str>) -> Result<Vec<String>, String> {
        files::prepare(&self.root)?;
        let mut keys = self.stored_keys(group, ".dpapi")?;
        let references = self.references(group)?;
        let mut candidates = references.clone();
        candidates.extend(self.stored_keys(group, ".retiring")?);
        for id in candidates {
            if keys.contains(&id) {
                continue;
            }
            if self.legacy.get(&id)?.is_some() {
                keys.insert(id);
            } else if !references.contains(&id) {
                // Absence alone must not discard an outstanding deletion.
                self.clear(&id)?;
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
