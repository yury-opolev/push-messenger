#![allow(unsafe_code)]
use super::*;
use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
    url::{CFURL, CFURLRef},
};
use std::os::unix::fs::symlink;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
    fn LSSetDefaultHandlerForURLScheme(scheme: CFStringRef, handler: CFStringRef) -> i32;
    fn LSRegisterURL(url: CFURLRef, update: u8) -> i32;
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Bundle {
    plist: Vec<u8>,
    executable: PathBuf,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Snapshot {
    effective: Option<String>,
    bundle: Option<Bundle>,
}
fn path(scheme: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("No per-user Library directory")?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/push-messenger/oauth-handlers")
        .join(format!("{scheme}.app")))
}
fn bundle_id(scheme: &str) -> String {
    format!(
        "com.push-messenger.oauth.{:x}",
        Sha256::digest(scheme.as_bytes())
    )
}
fn default_handler(scheme: &str) -> Option<String> {
    let scheme = CFString::new(scheme);
    // SAFETY: Live CFString input; Copy follows the Core Foundation ownership rule.
    let value = unsafe { LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef()) };
    if value.is_null() {
        None
    } else {
        // SAFETY: Non-null owned CFString returned by the Copy function.
        Some(unsafe { CFString::wrap_under_create_rule(value) }.to_string())
    }
}
pub(super) fn snapshot(scheme: &str) -> Result<Snapshot, String> {
    let root = path(scheme)?;
    let bundle = if root.exists() {
        let contents = root.join("Contents");
        let plist = std::fs::read(contents.join("Info.plist"))
            .map_err(|_| "Cannot preserve URL handler app manifest")?;
        if plist.len() > 64 * 1024 {
            return Err("URL handler manifest is too large".into());
        }
        let executable = std::fs::read_link(contents.join("MacOS/push-agent-tray-oauth")).map_err(
            |_| "Existing URL handler app is not a tray executable link; refusing to overwrite it",
        )?;
        Some(Bundle { plist, executable })
    } else {
        None
    };
    Ok(Snapshot {
        effective: default_handler(scheme),
        bundle,
    })
}
pub(super) fn handler(value: &Snapshot) -> Option<String> {
    value.effective.clone().or_else(|| {
        value
            .bundle
            .as_ref()
            .map(|_| "an existing URL handler app".into())
    })
}
fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
pub(super) fn desired(scheme: &str, exe: &Path, _current: &Snapshot) -> Result<Snapshot, String> {
    let id = bundle_id(scheme);
    // A user-owned URL-type bundle uses the SAME signed tray executable, not an
    // OAuth helper or modified signed application bundle. LaunchServices delivers
    // an open-URL AppleEvent; the callback-only entry point relays it over IPC.
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{id}</string>
<key>CFBundleName</key><string>push-agent-tray OAuth callback</string>
<key>CFBundleExecutable</key><string>push-agent-tray-oauth</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSUIElement</key><true/>
<key>LSEnvironment</key><dict><key>PUSH_TRAY_OAUTH_RELAY</key><string>1</string></dict>
<key>CFBundleURLTypes</key><array><dict>
<key>CFBundleURLName</key><string>{id}</string>
<key>CFBundleTypeRole</key><string>Editor</string>
<key>CFBundleURLSchemes</key><array><string>{}</string></array>
</dict></array></dict></plist>"#,
        xml(scheme)
    );
    Ok(Snapshot {
        effective: Some(id),
        bundle: Some(Bundle {
            plist: plist.into_bytes(),
            executable: exe.into(),
        }),
    })
}
pub(super) fn owned(current: &Snapshot, installed: &Snapshot) -> bool {
    current.bundle == installed.bundle && current.effective == installed.effective
}
fn register(root: &Path) -> Result<(), String> {
    let url = CFURL::from_path(root, true).ok_or("Invalid URL handler app path")?;
    // SAFETY: A live file CFURL; LaunchServices does not retain caller-owned references.
    if unsafe { LSRegisterURL(url.as_concrete_TypeRef(), 1) } != 0 {
        return Err("LaunchServices refused URL handler registration".into());
    }
    Ok(())
}
pub(super) fn apply(scheme: &str, value: &Snapshot) -> Result<(), String> {
    let root = path(scheme)?;
    if let Some(bundle) = &value.bundle {
        let contents = root.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS"))
            .map_err(|_| "Cannot create per-user URL handler app")?;
        let executable = contents.join("MacOS/push-agent-tray-oauth");
        if executable.symlink_metadata().is_ok() {
            std::fs::remove_file(&executable)
                .map_err(|_| "Cannot update URL handler executable link")?;
        }
        symlink(&bundle.executable, &executable)
            .map_err(|_| "Cannot link the tray URL handler executable")?;
        std::fs::write(contents.join("Info.plist"), &bundle.plist)
            .map_err(|_| "Cannot write URL handler manifest")?;
        register(&root)?;
    }
    if let Some(handler) = &value.effective {
        let scheme = CFString::new(scheme);
        let handler = CFString::new(handler);
        // SAFETY: Both CFStrings remain live throughout this synchronous call.
        if unsafe {
            LSSetDefaultHandlerForURLScheme(
                scheme.as_concrete_TypeRef(),
                handler.as_concrete_TypeRef(),
            )
        } != 0
        {
            return Err(
                "macOS requires you to approve the tray as this scheme's default application"
                    .into(),
            );
        }
    }
    if value.bundle.is_none() && root.exists() {
        let status = std::process::Command::new("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister")
            .arg("-u").arg(&root).status().map_err(|_| "Cannot unregister URL handler app")?;
        if !status.success() {
            return Err("Cannot unregister URL handler app".into());
        }
        // Only files created by this component are removed; never recurse through a bundle.
        let contents = root.join("Contents");
        std::fs::remove_file(contents.join("MacOS/push-agent-tray-oauth"))
            .map_err(|_| "Cannot remove URL handler link")?;
        std::fs::remove_file(contents.join("Info.plist"))
            .map_err(|_| "Cannot remove URL handler manifest")?;
        std::fs::remove_dir(contents.join("MacOS"))
            .map_err(|_| "URL handler bundle changed externally")?;
        std::fs::remove_dir(&contents).map_err(|_| "URL handler bundle changed externally")?;
        std::fs::remove_dir(&root).map_err(|_| "URL handler bundle changed externally")?;
    }
    Ok(())
}
pub(super) fn usable(scheme: &str, _exe: &Path, value: &Snapshot) -> Result<(), String> {
    if value.effective.as_deref() != Some(&bundle_id(scheme)) {
        return Err(
            "macOS has not approved the tray as the default application for this scheme".into(),
        );
    }
    Ok(())
}
