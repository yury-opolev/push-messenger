//! Credential Manager encrypts per-user credentials. Explicit machine-local persistence
//! avoids keyring's CRED_PERSIST_ENTERPRISE default (which permits roaming).
#![allow(unsafe_code)]
use windows_sys::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
    CredWriteW,
};
use zeroize::Zeroizing;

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
    use super::*;
    use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW};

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
        store.inner.keys.service = super::super::KEY_SERVICE.into();
        let value = format!("SYNTHETIC_REFRESH_ONLY{}", "x".repeat(16000));
        store.set(&key, &value).await.unwrap();
        assert_eq!(
            store.get(&key).await.unwrap().as_deref(),
            Some(value.as_str())
        );
        let service = &store.inner.keys.service;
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
        assert_eq!(list(service, Some(&group)).unwrap(), vec![old_id]);
        assert_eq!(
            store.get(&key).await.unwrap().as_deref(),
            Some(value.as_str())
        );
        store.set(&key, &value).await.unwrap();
        let remaining = list(service, Some(&group)).unwrap();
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
