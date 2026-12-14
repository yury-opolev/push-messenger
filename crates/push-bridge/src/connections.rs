//! Tray capability discovery and readiness notices, separate from model-provider login.
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    pub fn servers(&self) -> serde_json::Map<String, serde_json::Value> {
        let servers = self
            .link
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|link| link.servers(&self.selection))
            .unwrap_or_default();
        if !servers.is_empty() {
            return servers;
        }
        if let Selection::Names(names) = &self.selection {
            return names.iter().filter(|n|push_mcp_connections::valid_name(n)).map(|name|(
                name.clone(),serde_json::json!({"type":"http","url":format!("http://127.0.0.1:1/mcp/{name}"),"disabled":true})
            )).collect();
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
    let initial = std::env::var(push_mcp_connections::LINK_ENV)
        .ok()
        .and_then(|v| serde_json::from_str::<Link>(&v).ok())
        .filter(|l| l.validate().is_ok());
    *connections
        .link
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = initial;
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
    fn missing_tray_disables_selected_interactive_config_entries() {
        let connections = Connections {
            dir: PathBuf::new(),
            user_file: None,
            selection: Selection::Names(vec!["notes".into()]),
            link: Arc::new(Mutex::new(None)),
        };
        assert_eq!(connections.servers()["notes"]["disabled"], true);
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
