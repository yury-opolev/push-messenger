//! Tray capability discovery and readiness notices, separate from model-provider login.
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use push_bridge_control::instance_id;
use push_mcp_connections::{Link, Selection};
use tokio::sync::mpsc;

use crate::backend::BackendEvent;

#[derive(Clone)]
pub struct Connections {
    pub dir: PathBuf,
    pub user_file: Option<PathBuf>,
    pub selection: Selection,
    pub link: Arc<Mutex<Option<Link>>>,
}

impl Connections {
    /// The servers Coda gets. Each carries the bridge's instance id, so the tray knows which
    /// bridge an MCP request is for (the audit trail's record_mcp).
    pub fn servers(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut servers = Link {
            connections: vec![],
        }
        .servers(&self.selection);
        if let Some(bridge_dir) = self.dir.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            let env = serde_json::json!({ push_mcp_connections::adapter::INSTANCE_ENV: instance_id(bridge_dir) });
            for server in servers.values_mut() {
                server["env"] = env.clone();
            }
        }
        servers
    }
}

/// Starts only for a configured selection. Discovery is same-user checked and bounded.
/// A state transition sends one owner note; becoming ready never restarts a backend.
pub async fn monitor(
    connections: Connections,
    events: mpsc::UnboundedSender<BackendEvent>,
) -> tokio::task::JoinHandle<()> {
    if let Ok(link) = push_mcp_connections::discover().await {
        *connections
            .link
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(link);
    }
    tokio::spawn(async move {
        let mut previous = HashSet::new();
        loop {
            let notices = {
                let link = connections
                    .link
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match link.as_ref() {
                    Some(link)=>link.notices(&connections.selection),
                    None=>match &connections.selection {
                        Selection::Names(names)=>names.iter().map(|n|format!("{n} is not signed in on this machine; sign in from the tray")).collect(),
                        _=>vec!["Tray connections are unavailable on this machine; start the tray and sign in".into()]
                    }
                }
            };
            previous = notify_changes(&events, previous, notices);
            tokio::time::sleep(Duration::from_secs(5)).await;
            match push_mcp_connections::discover().await {
                Ok(link) => {
                    *connections
                        .link
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(link)
                }
                Err(_) => {
                    let mut link = connections
                        .link
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(link) = link.as_mut() {
                        for s in &mut link.connections {
                            s.state = push_mcp_connections::State::Failing;
                        }
                    }
                }
            }
        }
    })
}

fn notify_changes(
    events: &mpsc::UnboundedSender<BackendEvent>,
    previous: HashSet<String>,
    notices: Vec<String>,
) -> HashSet<String> {
    let current: HashSet<_> = notices.into_iter().collect();
    for notice in current.difference(&previous) {
        let _ = events.send(BackendEvent::Error(notice.clone()));
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_tray_still_injects_fast_failing_stdio_adapter() {
        let connections = Connections {
            dir: PathBuf::new(),
            user_file: None,
            selection: Selection::Names(vec!["notes".into()]),
            link: Arc::new(Mutex::new(None)),
        };
        assert_eq!(
            connections.servers()["notes"]["args"],
            serde_json::json!(["connect", "notes"])
        );
        assert!(connections.servers()["notes"].get("url").is_none());
    }
    #[test]
    fn each_server_names_the_bridge_that_started_it() {
        let dir = std::path::Path::new("bridge-folder");
        let connections = Connections {
            dir: dir.join("coda-mcp"),
            user_file: None,
            selection: Selection::Names(vec!["notes".into()]),
            link: Arc::new(Mutex::new(None)),
        };

        let servers = connections.servers();

        assert_eq!(
            servers["notes"]["env"][push_mcp_connections::adapter::INSTANCE_ENV],
            instance_id(dir)
        );
    }

    #[test]
    fn owner_notice_is_once_per_unready_transition() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let notes = vec!["notes is not signed in on this machine; sign in from the tray".into()];
        let previous = notify_changes(&sender, HashSet::new(), notes.clone());
        assert!(matches!(receiver.try_recv(), Ok(BackendEvent::Error(_))));
        let previous = notify_changes(&sender, previous, notes.clone());
        assert!(receiver.try_recv().is_err());
        let previous = notify_changes(&sender, previous, vec![]);
        let _ = notify_changes(&sender, previous, notes);
        assert!(matches!(receiver.try_recv(), Ok(BackendEvent::Error(_))));
    }
}
