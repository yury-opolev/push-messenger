#![allow(unsafe_code)]
use super::*;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::ptr;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, INHERIT_ONLY_ACE, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

struct Local(PSECURITY_DESCRIPTOR);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns a LocalAlloc allocation returned by a Win32 API.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn sid_string(sid: PSID) -> std::io::Result<String> {
    if sid.is_null() {
        return Err(std::io::Error::other("missing credential owner"));
    }
    let mut text = ptr::null_mut();
    // SAFETY: sid belongs to the live descriptor returned by GetNamedSecurityInfoW.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let allocation = Local(text.cast());
    let mut len = 0;
    // SAFETY: the successful API returns a NUL-terminated UTF-16 allocation.
    unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        drop(allocation);
        Ok(value)
    }
}

pub(super) fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub(super) fn create_dir(path: &Path) -> std::io::Result<()> {
    let sid = push_bridge_control::transport::current_user_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut descriptor = ptr::null_mut();
    // SAFETY: NUL-terminated SDDL and valid out pointer, released by Local.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let descriptor = Local(descriptor);
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: path, attrs and descriptor remain valid for the duration of the call.
    if unsafe { CreateDirectoryW(wide(path).as_ptr(), &attrs) } == 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    validate(path, true)
}

pub(super) fn validate(path: &Path, directory: bool) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) || (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(std::io::Error::other("credential path rejected"));
    }
    let sid = push_bridge_control::transport::current_user_sid()?;
    let mut descriptor = ptr::null_mut();
    let mut owner = ptr::null_mut();
    let mut acl: *mut ACL = ptr::null_mut();
    // SAFETY: all requested out pointers are valid; descriptor is freed by Local.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    let _descriptor = Local(descriptor);
    if sid_string(owner)? != sid || acl.is_null() {
        return Err(std::io::Error::other("credential owner or ACL rejected"));
    }
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: the live descriptor and both out pointers are valid.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0
        || (directory && control & SE_DACL_PROTECTED == 0)
    {
        return Err(std::io::Error::other("credential inheritance rejected"));
    }
    let mut sids = Vec::new();
    // SAFETY: GetNamedSecurityInfoW returned a non-null ACL in a live descriptor.
    for index in 0..unsafe { (*acl).AceCount } {
        let mut ace = ptr::null_mut();
        // SAFETY: index is within AceCount and ace is a valid out pointer.
        if unsafe { GetAce(acl, u32::from(index), &mut ace) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: GetAce returned a valid ACE; only allow ACEs are read as this type.
        if unsafe { (*ace).Header.AceType } != 0 {
            return Err(std::io::Error::other("credential ACE rejected"));
        }
        // SAFETY: the type check above establishes an ACCESS_ALLOWED_ACE.
        let (mask, flags) = unsafe { ((*ace).Mask, u32::from((*ace).Header.AceFlags)) };
        let inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
        if mask != FILE_ALL_ACCESS
            || flags & INHERIT_ONLY_ACE != 0
            || (directory && flags & inherit != inherit)
        {
            return Err(std::io::Error::other("credential ACE permissions rejected"));
        }
        // SAFETY: an allow ACE's variable-size SID starts at SidStart.
        sids.push(sid_string(
            unsafe { &raw const (*ace).SidStart }.cast_mut().cast(),
        )?);
    }
    sids.sort();
    let mut expected = vec![sid, "S-1-5-18".into()];
    expected.sort();
    if sids != expected {
        return Err(std::io::Error::other("credential ACL rejected"));
    }
    Ok(())
}

pub(super) fn open_read(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub(super) fn private_options(options: &mut OpenOptions) {
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
}

pub(super) fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    // SAFETY: both paths are NUL-terminated and valid through this synchronous call.
    if unsafe {
        MoveFileExW(
            wide(from).as_ptr(),
            wide(to).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn sync_parent(_path: &Path) -> std::io::Result<()> {
    // MoveFileExW uses WRITE_THROUGH; opening directories for FlushFileBuffers
    // would require privileges the per-user tray deliberately does not request.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_directory_rejects_acl_without_private_inherited_full_access() {
        let sid = push_bridge_control::transport::current_user_sid().unwrap();
        for ace in [
            format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)"),
            format!("D:P(A;OICI;FR;;;{sid})(A;OICI;FA;;;SY)"),
            format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FR;;;WD)"),
        ] {
            let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "push-envelope-acl-{}",
                oauth2::CsrfToken::new_random().secret()
            ));
            let sddl: Vec<u16> = ace.encode_utf16().chain(Some(0)).collect();
            let mut descriptor = ptr::null_mut();
            assert_ne!(
                // SAFETY: NUL-terminated test descriptor, valid out pointer.
                unsafe {
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        sddl.as_ptr(),
                        SDDL_REVISION_1,
                        &mut descriptor,
                        ptr::null_mut(),
                    )
                },
                0
            );
            let descriptor = Local(descriptor);
            let attrs = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: 0,
            };
            // SAFETY: unique synthetic directory, valid descriptor and path.
            assert_ne!(unsafe { CreateDirectoryW(wide(&path).as_ptr(), &attrs) }, 0);
            let result = validate(&path, true);
            fs::remove_dir(&path).unwrap();
            assert!(result.is_err());
        }
    }
}
