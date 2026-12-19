//! Credential Manager encrypts per-user credentials. Explicit machine-local persistence
//! avoids keyring's CRED_PERSIST_ENTERPRISE default (which permits roaming).
#![allow(unsafe_code)]
use windows_sys::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
    CredWriteW,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::{Zeroize, Zeroizing};

pub(super) struct UserProtection;

enum KeyOperation {
    Protect,
    Unprotect,
}

struct LocalBlob(CRYPT_INTEGER_BLOB);

impl LocalBlob {
    fn new() -> Self {
        Self(CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        })
    }

    fn bytes(&self) -> &[u8] {
        if self.0.pbData.is_null() {
            return &[];
        }
        // SAFETY: a successful DPAPI call owns this allocation until LocalBlob drops.
        unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
    }

    fn erase(&mut self) {
        if !self.0.pbData.is_null() {
            // SAFETY: this is the writable allocation returned by DPAPI, still owned here.
            unsafe {
                std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
            }
        }
    }
}

impl Drop for LocalBlob {
    fn drop(&mut self) {
        self.erase();
        if !self.0.pbData.is_null() {
            // SAFETY: release exactly the DPAPI allocation, after clearing its plaintext.
            unsafe { windows_sys::Win32::Foundation::LocalFree(self.0.pbData.cast()) };
        }
    }
}

fn blob(value: &[u8]) -> Result<CRYPT_INTEGER_BLOB, String> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: value
            .len()
            .try_into()
            .map_err(|_| "invalid encrypted credential; sign in again")?,
        pbData: value.as_ptr().cast_mut(),
    })
}

fn key_operation(value: &[u8], id: &str, operation: KeyOperation) -> Result<LocalBlob, String> {
    let input = blob(value)?;
    let mut entropy_bytes = b"push-agent-tray.mcp.keys\0".to_vec();
    entropy_bytes.extend_from_slice(id.as_bytes());
    let entropy = blob(&entropy_bytes)?;
    let mut output = LocalBlob::new();
    // SAFETY: input and entropy buffers live throughout the call; output is writable.
    // UI is forbidden and LOCAL_MACHINE is never set, so protection is user-scoped.
    let success = unsafe {
        match operation {
            KeyOperation::Protect => CryptProtectData(
                &input,
                std::ptr::null(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            ),
            KeyOperation::Unprotect => CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            ),
        }
    };
    if success == 0 {
        // SAFETY: immediately retrieve the failure code before dropping native allocations.
        let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        let operation = match operation {
            KeyOperation::Protect => "write",
            KeyOperation::Unprotect => "read",
        };
        return Err(format!(
            "OS secure store {operation} failed (Win32 error {error})"
        ));
    }
    Ok(output)
}

impl super::protected::Protection for UserProtection {
    fn protect(&self, id: &str, value: &[u8]) -> Result<Vec<u8>, String> {
        if value.len() != 32 {
            return Err("invalid encrypted credential; sign in again".into());
        }
        key_operation(value, id, KeyOperation::Protect).map(|output| output.bytes().to_vec())
    }

    fn unprotect(&self, id: &str, value: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        let output = key_operation(value, id, KeyOperation::Unprotect)?;
        if output.bytes().len() != 32 {
            return Err("invalid encrypted credential; sign in again".into());
        }
        Ok(Zeroizing::new(output.bytes().to_vec()))
    }
}

pub(super) fn list(service: &str, group: Option<&str>) -> Result<Vec<String>, String> {
    use windows_sys::Win32::{
        Foundation::{ERROR_NOT_FOUND, GetLastError},
        Security::Credentials::{CredEnumerateW, CredFree},
    };
    // Both the short group and the former full SHA-256 group must be discoverable.
    let prefix = group.map_or_else(|| "v2.".to_owned(), |g| format!("v2.{}", &g[..32]));
    let filter: Vec<u16> = format!("{prefix}*").encode_utf16().chain(Some(0)).collect();
    let mut count = 0;
    let mut credentials = std::ptr::null_mut();
    // SAFETY: the filter is terminated and both output pointers are writable.
    if unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut credentials) } == 0 {
        // SAFETY: GetLastError has no preconditions and immediately follows the failed call.
        return if unsafe { GetLastError() } == ERROR_NOT_FOUND {
            Ok(Vec::new())
        } else {
            Err("OS secure store unavailable".into())
        };
    }
    let result = (|| {
        let mut keys = Vec::new();
        let suffix = format!(".{service}");
        for index in 0..count as usize {
            // SAFETY: successful enumeration owns count initialized credential pointers.
            let target = unsafe { (**credentials.add(index)).TargetName };
            // SAFETY: Credential Manager returns a valid terminated target-name string.
            let name = unsafe {
                let mut len = 0;
                while *target.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16(std::slice::from_raw_parts(target, len))
            }
            .map_err(|_| "OS secure store unavailable")?;
            if let Some(key) = name.strip_suffix(&suffix) {
                keys.push(key.to_owned());
            }
        }
        Ok(keys)
    })();
    // SAFETY: release exactly the allocation returned by successful enumeration.
    unsafe { CredFree(credentials.cast()) };
    result
}

pub(super) fn set(service: &str, key: &str, value: &[u8]) -> Result<(), String> {
    let target: Vec<u16> = format!("{key}.{service}")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let username: Vec<u16> = "push-agent-tray".encode_utf16().chain(Some(0)).collect();
    if target.len() > 129 || username.len() > 33 {
        return Err("credential name exceeds OS secure store limit".into());
    }
    let mut blob = Zeroizing::new(value.to_vec());
    if blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
        return Err("credential exceeds OS secure store limit".into());
    }
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_ptr().cast_mut(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        // This is a persistence policy, NOT the unrelated DPAPI
        // CRYPTPROTECT_LOCAL_MACHINE flag. The credential remains per-user.
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: username.as_ptr().cast_mut(),
        ..Default::default()
    };
    // SAFETY: all pointed-to buffers are initialized and live throughout CredWriteW.
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        // SAFETY: immediately retrieve the failure code without exposing credential fields.
        let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        Err(format!(
            "OS secure store write failed (Win32 error {error})"
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::protected::Protection;
    use super::*;
    use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW};

    #[test]
    fn dpapi_binds_the_id_and_clears_native_plaintext_before_free() {
        let secret: Vec<u8> = (0..32).collect();
        let protected = UserProtection.protect("synthetic-key-a", &secret).unwrap();
        assert_eq!(
            UserProtection
                .unprotect("synthetic-key-a", &protected)
                .unwrap()
                .as_slice(),
            secret
        );
        assert!(
            UserProtection
                .unprotect("synthetic-key-b", &protected)
                .is_err()
        );
        let mut plaintext =
            key_operation(&protected, "synthetic-key-a", KeyOperation::Unprotect).unwrap();
        assert_eq!(plaintext.bytes(), secret);
        plaintext.erase();
        assert!(plaintext.bytes().iter().all(|byte| *byte == 0));
    }

    #[tokio::test]
    async fn native_dpapi_file_swap_fails_closed() {
        use crate::runtime::{TokenStore, store::SyntheticStore};
        let first_name = format!("dpapi-a-{}", oauth2::CsrfToken::new_random().secret());
        let second_name = format!("dpapi-b-{}", oauth2::CsrfToken::new_random().secret());
        let first = SyntheticStore::new(first_name.clone());
        let second = SyntheticStore::new(second_name.clone());
        first.set(&first_name, "SYNTHETIC_REFRESH_A").await.unwrap();
        second
            .set(&second_name, "SYNTHETIC_REFRESH_B")
            .await
            .unwrap();
        let first_file = protected_file(&first.inner.root);
        let second_file = protected_file(&second.inner.root);
        std::fs::copy(first_file, second_file).unwrap();
        assert!(second.get(&second_name).await.is_err());
    }

    #[tokio::test]
    async fn native_legacy_key_is_removed_after_successful_dpapi_resave() {
        use crate::runtime::{
            TokenStore,
            store::{SyntheticStore, envelope::Keys},
        };
        for full_group in [false, true] {
            let isolation = oauth2::CsrfToken::new_random();
            let connection = format!("dpapi-migration-{}", isolation.secret());
            let mut store = SyntheticStore::new(connection.clone());
            store.inner.keys.legacy.service = format!("pdp.{}", &isolation.secret()[..12]);
            store
                .set(&connection, "SYNTHETIC_REFRESH_BEFORE")
                .await
                .unwrap();
            let path = protected_file(&store.inner.root);
            let file_name = path.file_name().unwrap().to_str().unwrap();
            let current_id = file_name
                .strip_prefix("key-")
                .unwrap()
                .strip_suffix(".dpapi")
                .unwrap();
            let legacy_id = if full_group {
                format!(
                    "v2.{}.{}",
                    super::super::envelope::id(&connection),
                    current_id.rsplit('.').next().unwrap()
                )
            } else {
                current_id.to_owned()
            };
            let secret = store.inner.keys.get(current_id).unwrap().unwrap();
            let service = store.inner.keys.legacy.service.clone();
            set(&service, &legacy_id, &secret).unwrap();
            super::super::files::remove(&path).unwrap();
            assert_eq!(
                store.get(&connection).await.unwrap().as_deref(),
                Some("SYNTHETIC_REFRESH_BEFORE")
            );
            store
                .set(&connection, "SYNTHETIC_REFRESH_AFTER")
                .await
                .unwrap();
            assert!(matches!(
                keyring::Entry::new(&service, &legacy_id)
                    .unwrap()
                    .get_secret(),
                Err(keyring::Error::NoEntry)
            ));
            assert_eq!(
                store.get(&connection).await.unwrap().as_deref(),
                Some("SYNTHETIC_REFRESH_AFTER")
            );
            assert!(
                super::super::files::validate_file(&protected_file(&store.inner.root)).unwrap()
            );
        }
    }

    fn protected_file(root: &std::path::Path) -> std::path::PathBuf {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "dpapi")
            })
            .unwrap()
    }

    #[tokio::test]
    #[ignore = "writes/deletes an isolated synthetic native credential; opt in explicitly"]
    async fn native_store_is_user_scoped_machine_local_and_rejects_oversize() {
        use crate::runtime::{
            TokenStore,
            store::{SyntheticStore, envelope::Keys},
        };
        let key = format!(
            "synthetic-test-{}-{}",
            std::process::id(),
            oauth2::CsrfToken::new_random().secret()
        );
        let mut store = SyntheticStore::new(key.clone());
        store.inner.keys.legacy.service = super::super::KEY_SERVICE.into();
        let value = format!("SYNTHETIC_REFRESH_ONLY{}", "x".repeat(16000));
        store.set(&key, &value).await.unwrap();
        assert_eq!(
            store.get(&key).await.unwrap().as_deref(),
            Some(value.as_str())
        );
        let service = &store.inner.keys.legacy.service;
        let protected_path = protected_file(&store.inner.root);
        let protected_name = protected_path.file_name().unwrap().to_str().unwrap();
        let native_id = protected_name
            .strip_prefix("key-")
            .unwrap()
            .strip_suffix(".dpapi")
            .unwrap();
        let native_key = store.inner.keys.get(native_id).unwrap().unwrap();
        set(service, native_id, &native_key).unwrap();
        super::super::files::remove(&protected_path).unwrap();
        let keys = list(service, Some(&super::super::envelope::id(&key))).unwrap();
        assert_eq!(keys.len(), 1);
        assert!(format!("{}.{}", keys[0], service).encode_utf16().count() <= 128);
        let target: Vec<u16> = format!("{}.{}", keys[0], service)
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut credential = std::ptr::null_mut();
        // SAFETY: this reads only the unique synthetic entry created above.
        let success = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
        assert_ne!(success, 0);
        // SAFETY: CredReadW succeeded and owns this initialized allocation until CredFree.
        assert_eq!(unsafe { (*credential).Persist }, CRED_PERSIST_LOCAL_MACHINE);
        // SAFETY: the same successfully read allocation is still live.
        assert_eq!(unsafe { (*credential).CredentialBlobSize }, 32);
        // SAFETY: the successful read owns a terminated username until CredFree.
        let username_len = unsafe {
            let username = (*credential).UserName;
            let mut len = 0;
            while !username.is_null() && *username.add(len) != 0 {
                len += 1;
            }
            len
        };
        // SAFETY: release exactly the allocation returned above.
        unsafe { CredFree(credential.cast()) };
        assert!(username_len <= 32, "username must not duplicate the key ID");
        assert_eq!(
            set(&format!("{service}{}", "x".repeat(128)), &keys[0], &[7; 32]),
            Err("credential name exceeds OS secure store limit".into())
        );
        let group = super::super::envelope::id(&key);
        let old_id = format!("v2.{group}.{}", keys[0].rsplit('.').next().unwrap());
        let secret = store.inner.keys.get(&keys[0]).unwrap().unwrap();
        store.inner.keys.set(&old_id, &secret).unwrap();
        store.inner.keys.clear(&keys[0]).unwrap();
        for orphan_group in [&group[..], &group[..32]] {
            store
                .inner
                .keys
                .set(&format!("v2.{orphan_group}.{}", "ee".repeat(16)), &[7; 32])
                .unwrap();
        }
        store.cleanup().await.unwrap();
        assert_eq!(store.inner.keys.list(Some(&group)).unwrap(), vec![old_id]);
        assert_eq!(
            store.get(&key).await.unwrap().as_deref(),
            Some(value.as_str())
        );
        store.set(&key, &value).await.unwrap();
        let remaining = store.inner.keys.list(Some(&group)).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            super::super::envelope::versioned_group(&remaining[0])
                .unwrap()
                .len(),
            32
        );
        assert!(
            store
                .set(&key, &"x".repeat(super::super::envelope::MAX_PLAINTEXT + 1))
                .await
                .is_err()
        );
        assert_eq!(
            store.get(&key).await.unwrap().as_deref(),
            Some(value.as_str())
        );
        store.clear(&key).await.unwrap();
        assert!(store.get(&key).await.unwrap().is_none());
    }
}
