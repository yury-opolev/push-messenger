//! Desktop connection helpers without a UI toolkit.
pub use push_mcp_connections;
use std::path::Path;
use std::process::Stdio;

pub struct DesktopBrowser;

#[async_trait::async_trait]
impl push_mcp_connections::runtime::Browser for DesktopBrowser {
    async fn open(&self, url: &str) -> Result<(), String> {
        push_mcp_connections::secure_url(url)?;
        #[cfg(windows)]
        let mut command = crate::hidden_command(crate::system_program("explorer.exe"));
        #[cfg(target_os = "macos")]
        let mut command = crate::hidden_command("/usr/bin/open");
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut command = crate::hidden_command("xdg-open");
        let mut child = command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "cannot open the system browser")?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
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
