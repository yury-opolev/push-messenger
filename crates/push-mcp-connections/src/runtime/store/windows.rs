//! Credential Manager encrypts per-user credentials. Explicit machine-local persistence
//! avoids keyring's CRED_PERSIST_ENTERPRISE default (which permits roaming).
#![allow(unsafe_code)]
use windows_sys::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
    CredWriteW,
};
use zeroize::Zeroizing;

pub(super) fn set(service: &str, key: &str, value: &[u8]) -> Result<(), String> {
    let target: Vec<u16> = format!("{key}.{service}")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let username: Vec<u16> = key.encode_utf16().chain(Some(0)).collect();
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
        Err("OS secure store write failed".into())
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
        use crate::runtime::{SecureStore, TokenStore};
        let key = format!(
            "synthetic-test-{}-{}",
            std::process::id(),
            oauth2::CsrfToken::new_random().secret()
        );
        let store = SecureStore;
        let value = format!("SYNTHETIC_REFRESH_ONLY{}", "x".repeat(16000));
        store.set(&key, &value).await.unwrap();
        assert_eq!(
            store.get(&key).await.unwrap().as_deref(),
            Some(value.as_str())
        );
        let target: Vec<u16> = format!(
            "{}.{}",
            super::super::envelope::id(&key),
            super::super::KEY_SERVICE
        )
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
        // SAFETY: release exactly the allocation returned above.
        unsafe { CredFree(credential.cast()) };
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
