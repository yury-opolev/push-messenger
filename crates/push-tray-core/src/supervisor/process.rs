//! The real bridge process: what the tray starts, and the environment it gives it.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::{Child, Exit, Spawner};

/// The environment variable that tells a bridge which tray started it, for the audit trail's
/// record of the software behind an agent's actions.
pub const TRAY_VERSION_ENV: &str = "PUSH_TRAY_VERSION";

/// Starts `<bridge_exe> --dir <dir> run` with no window (`CREATE_NO_WINDOW` on Windows)
/// and stdin, stdout and stderr null (the bridge logs to its folder). The process is not
/// killed when the tray drops it or exits.
#[derive(Debug, Clone)]
pub struct ProcessSpawner {
    pub bridge_exe: PathBuf,
}

impl Spawner for ProcessSpawner {
    fn spawn(&self, dir: &Path) -> io::Result<Box<dyn Child>> {
        let child = self.command(dir).spawn()?;
        Ok(Box::new(ProcessChild(child)))
    }
}

impl ProcessSpawner {
    pub fn command(&self, dir: &Path) -> std::process::Command {
        let mut command = crate::hidden_command(&self.bridge_exe);
        command
            .arg("--dir")
            .arg(dir)
            .arg("run")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_remove(push_mcp_connections::LINK_ENV)
            .env(TRAY_VERSION_ENV, env!("CARGO_PKG_VERSION"));
        command
    }
}

struct ProcessChild(std::process::Child);

impl Child for ProcessChild {
    fn id(&self) -> Option<u32> {
        Some(self.0.id())
    }

    fn try_wait(&mut self) -> io::Result<Option<Exit>> {
        Ok(self.0.try_wait()?.map(|status| Exit {
            code: status.code(),
        }))
    }

    fn kill(&mut self) -> io::Result<()> {
        self.0.kill()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spawned_process_has_an_id_and_an_exit() {
        // The test program itself, which refuses the bridge's arguments and exits at once.
        let spawner = ProcessSpawner {
            bridge_exe: std::env::current_exe().unwrap(),
        };
        let mut child = spawner.spawn(Path::new("agent")).unwrap();

        assert!(child.id().is_some());
        let exit = loop {
            if let Some(exit) = child.try_wait().unwrap() {
                break exit;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(exit.code.is_some());
        child.kill().ok();
    }

    #[test]
    fn the_bridge_is_told_the_version_of_the_tray_that_starts_it() {
        let spawner = ProcessSpawner {
            bridge_exe: PathBuf::from("push-agent-bridge"),
        };

        let command = spawner.command(Path::new("agent"));

        let version = command
            .get_envs()
            .find(|(name, _)| *name == TRAY_VERSION_ENV)
            .and_then(|(_, value)| value)
            .expect("the tray version is set");
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
    }
}
