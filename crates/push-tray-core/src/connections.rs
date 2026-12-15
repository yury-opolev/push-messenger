//! Desktop connection helpers without a UI toolkit.
pub use push_mcp_connections;
use std::path::Path;
#[cfg(not(windows))]
use std::process::Stdio;

pub struct DesktopBrowser;

#[async_trait::async_trait]
impl push_mcp_connections::runtime::Browser for DesktopBrowser {
    async fn open(&self, url: &str) -> Result<(), String> {
        open_url(url).await
    }
}

/// Open a validated HTTPS URL without interpreting it as a command or file path.
pub async fn open_url(url: &str) -> Result<(), String> {
    validate_browser_url(url)?;
    let url = url.to_owned();
    tokio::task::spawn_blocking(move || launch_url(&url))
        .await
        .map_err(|_| "system browser launcher failed".to_owned())?
        .map_err(|error| format!("cannot open the system browser: {error}"))
}

fn validate_browser_url(url: &str) -> Result<(), String> {
    if url.chars().any(char::is_control) {
        return Err("browser URL contains control characters".to_owned());
    }
    push_mcp_connections::secure_url(url)?;
    Ok(())
}

#[cfg(not(windows))]
fn launch_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = crate::hidden_command("/usr/bin/open");
    #[cfg(not(target_os = "macos"))]
    let mut command = crate::hidden_command("xdg-open");
    let mut child = command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(windows)]
fn open_url_with(
    url: &str,
    launcher: impl FnOnce(&mut windows_sys::Win32::UI::Shell::SHELLEXECUTEINFOW) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    validate_browser_url(url).map_err(std::io::Error::other)?;
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    let file: Vec<u16> = url.encode_utf16().chain([0]).collect();
    let mut request = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    launcher(&mut request)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn launch_url(url: &str) -> std::io::Result<()> {
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteExW;

    open_url_with(url, |request| {
        // SAFETY: Initialize this worker's COM apartment and balance either successful
        // initialization result. ShellExecute receives live terminated buffers and
        // NOASYNC keeps dispatch within their lifetime; no process handle is requested.
        unsafe {
            let result = CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            if result < 0 {
                return Err(std::io::Error::other(format!(
                    "browser COM initialization failed (HRESULT {result:#x})"
                )));
            }
            let opened = ShellExecuteExW(request);
            let error = (opened == 0).then(std::io::Error::last_os_error);
            CoUninitialize();
            error.map_or(Ok(()), Err)
        }
    })
}

/// Read only the additive, non-secret selection; malformed/oversize files give none.
pub fn selection(dir: &Path) -> push_mcp_connections::Selection {
    use std::io::Read;
    let read = || -> Option<push_mcp_connections::Selection> {
        let mut bytes = Vec::new();
        std::fs::File::open(dir.join("config.json"))
            .ok()?
            .take(65537)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 65536 {
            return None;
        }
        let value: serde_json::Value =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()?;
        serde_json::from_value(value.get("connections")?.clone()).ok()
    };
    read().unwrap_or_default()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_launches_long_https_url_unchanged_without_a_command_line() {
        let url = format!(
            "https://login.example.com/authorize?scope={}&state=a_b-c%20d&code_challenge=x=y",
            "scope%20".repeat(300)
        );
        assert!(url.len() >= 2000);
        open_url_with(&url, |request| {
            // SAFETY: The launcher seam lends live NUL-terminated UTF-16 buffers.
            #[allow(unsafe_code)]
            unsafe fn text(ptr: *const u16) -> String {
                let mut len = 0;
                // SAFETY: The request owns the terminated buffer for this call.
                unsafe {
                    while *ptr.add(len) != 0 {
                        len += 1;
                    }
                    String::from_utf16(std::slice::from_raw_parts(ptr, len)).unwrap()
                }
            }
            #[allow(unsafe_code)]
            unsafe {
                assert_eq!(text(request.lpVerb), "open");
                assert_eq!(text(request.lpFile), url);
            }
            assert!(request.lpParameters.is_null());
            assert!(request.lpDirectory.is_null());
            assert_eq!(request.nShow, 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn windows_refuses_unsafe_urls_before_dispatch() {
        for url in [
            "http://example.com/",
            "file:///C:/Windows",
            "javascript:alert(1)",
            "com.example.app://auth",
            "https://user:password@example.com/",
            "https://example.com/#fragment",
            "https://example.com/?value=a\0b",
            "https://example.com/?value=a\nb",
        ] {
            let result = open_url_with(url, |_| panic!("unsafe URL reached the launcher"));
            assert!(result.is_err(), "accepted {url:?}");
        }
    }

    #[test]
    fn windows_dispatch_failure_does_not_expose_authorization_url() {
        let result = open_url_with("https://example.com/?code=private", |_| {
            Err(std::io::Error::from_raw_os_error(5))
        });
        let error = result.unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
        assert!(!error.to_string().contains("private"));
    }
}
