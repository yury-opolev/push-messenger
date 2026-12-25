//! `claude-channel`: the bridge as the MCP server of one Claude Code session. Claude Code
//! starts it and ends it.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use push_bridge::backend::{Backend, BackendEvent};
use push_bridge::claude::{Channel, ClaudeBackend};
use push_bridge::config::{BackendKind, Config, EchoConfig};
use push_bridge::echo::EchoBackend;
use push_bridge::setup::try_take;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::Failure;

/// Held while a session uses the agent.
const LOCK_FILE: &str = "claude-session.lock";
/// A session that just ended may need this long to let go of the agent.
const LOCK_WAIT: Duration = Duration::from_secs(10);
const LOCK_RETRY: Duration = Duration::from_millis(250);

/// The folder of the session, as Claude Code tells its MCP servers.
const PROJECT_DIR: &str = "CLAUDE_PROJECT_DIR";

/// Set where the session's hooks ask the bridge before each tool; the setup script writes
/// both.
const GATED: &str = "PUSH_BRIDGE_CLAUDE_GATED";

/// Serves the session until it ends. When the bridge cannot run, the session hears why and
/// keeps its server.
pub async fn serve(dir: &Path) -> Result<(), Failure> {
    let channel = Channel::stdio();
    if std::env::var(GATED).is_ok_and(|value| value == "1")
        && let Some(project) = session_folder()
    {
        channel.set_gated(project);
    }
    let result = connect(dir, channel.clone()).await;
    let reason = match &result {
        Ok(()) => "the bridge was stopped",
        Err(failure) => &failure.message,
    };
    channel.fail(reason).await;
    channel.closed().await;
    result
}

async fn connect(dir: &Path, channel: Channel) -> Result<(), Failure> {
    let _lock = tokio::select! {
        lock = lock(dir) => lock?,
        () = channel.closed() => return Ok(()),
    };
    crate::run(dir, Some(channel)).await
}

/// One session at a time: two would answer for the same agent.
async fn lock(dir: &Path) -> Result<File, Failure> {
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        let taken = try_take(&dir.join(LOCK_FILE))
            .map_err(|error| Failure::general(format!("Cannot lock {}: {error}", dir.display())))?;
        match taken {
            Some(lock) => return Ok(lock),
            None if Instant::now() < deadline => tokio::time::sleep(LOCK_RETRY).await,
            None => {
                return Err(Failure::general(
                    "Another Claude session uses this agent. Close it, then start this one again.",
                ));
            }
        }
    }
}

/// The Claude backend runs inside a session, and only that backend does. The session takes
/// its rule for the owner's own agents from `config` here, once.
pub fn prepare(config: &Config, session: Option<&Channel>) -> Result<(), Failure> {
    if let Some(channel) = session {
        channel.set_own_agent_tools(config.own_agent_tools);
    }
    match (config.backend == BackendKind::Claude, session.is_some()) {
        (true, false) => Err(Failure::general(
            "Claude Code starts this agent's bridge: start Claude with claude-push.",
        )),
        (false, true) => Err(Failure::general(
            "This agent is not a Claude agent (backend in config.json).",
        )),
        _ => Ok(()),
    }
}

/// The roots and the folder that the bridge starts in: the session's own folder when the
/// configuration names none.
pub fn folders(config: &Config, dir: &Path, in_session: bool) -> Option<(Vec<PathBuf>, PathBuf)> {
    if !in_session {
        return config.folders(dir);
    }
    config.folders(&session_folder()?)
}

fn session_folder() -> Option<PathBuf> {
    let project = std::env::var_os(PROJECT_DIR).map(PathBuf::from);
    project.or_else(|| std::env::current_dir().ok())
}

/// Sends `true` on Ctrl-C, or when the session ends.
pub async fn stop_when_asked(claude: Option<Channel>, stop: watch::Sender<bool>) {
    let session_ended = async {
        match claude {
            Some(channel) => channel.closed().await,
            None => std::future::pending().await,
        }
    };
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
        tracing::info!(event = "ctrl_c");
    };
    tokio::select! {
        () = session_ended => {}
        () = ctrl_c => {}
    }
    let _ = stop.send(true);
}

/// The backend when it is not Coda.
pub fn other_backend(
    claude: Option<Channel>,
    has_contacts: bool,
    echo: EchoConfig,
    events: mpsc::UnboundedSender<BackendEvent>,
) -> Arc<dyn Backend> {
    match claude {
        Some(channel) => Arc::new(ClaudeBackend::new(channel, events, has_contacts)),
        None => Arc::new(EchoBackend::new(echo, events)),
    }
}
