//! Opens a page in the person's browser.

use std::process::{Command, Stdio};

/// Opens web pages; tests use one of their own.
pub trait Browser: Send + Sync {
    /// Opens `page`. It may fail without a word: the address is on standard error too.
    fn open(&self, page: &str);
}

/// The default browser of this user.
pub struct SystemBrowser;

impl Browser for SystemBrowser {
    fn open(&self, page: &str) {
        // One argument, never a shell: the address holds `&`.
        let _ = opener(page)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(windows)]
fn opener(page: &str) -> Command {
    let mut command = Command::new("rundll32.exe");
    command.args(["url.dll,FileProtocolHandler", page]);
    command
}

#[cfg(target_os = "macos")]
fn opener(page: &str) -> Command {
    let mut command = Command::new("open");
    command.arg(page);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn opener(page: &str) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(page);
    command
}
