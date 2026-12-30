//! Opens a page in the person's browser.

use std::process::{Command, Stdio};

/// Opens web pages; tests use one of their own.
pub trait Browser: Send + Sync {
    /// Opens `page`. It may fail without a word: the address is on standard error too.
    fn open(&self, page: &str);
}

/// The default browser of this user.
pub struct SystemBrowser {
    opener: fn(&str) -> Command,
}

impl Default for SystemBrowser {
    fn default() -> Self {
        Self { opener }
    }
}

impl Browser for SystemBrowser {
    fn open(&self, page: &str) {
        // One argument, never a shell: the address holds `&`.
        let _ = (self.opener)(page)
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

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://chat.example.com/connect#port=1&state=a%20b";

    #[test]
    fn the_address_is_one_argument_of_the_opener() {
        let command = opener(PAGE);
        assert_eq!(command.get_args().last().unwrap(), PAGE);
        assert!(command.get_args().count() <= 2);
    }

    /// A harmless program takes the browser's place.
    #[test]
    fn it_starts_the_opener_and_a_missing_one_is_no_failure() {
        let harmless = |_: &str| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.arg("--list");
            command
        };
        SystemBrowser { opener: harmless }.open(PAGE);
        let missing = |_: &str| Command::new("no-such-program-anywhere");
        SystemBrowser { opener: missing }.open(PAGE);
    }
}
