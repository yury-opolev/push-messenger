//! Starting the tray's MCP connections.

use std::sync::Arc;

use push_tray_core::connections::{self, push_mcp_connections::runtime::SecureStore};
use push_tray_core::mcp_audit::{EndpointDial, McpRouter};
use tauri::{AppHandle, Manager};

use super::{ConnectionManager, Shell};

/// Starts the tray's MCP connections. Each request through them is told to the bridge that
/// the adapter serves, for the audit trail.
pub(super) async fn start_connections(
    app: &AppHandle,
    configs: Vec<connections::push_mcp_connections::ConnectionConfig>,
) {
    let observer = McpRouter::start(Arc::new(EndpointDial));
    let started = ConnectionManager::start_observed(
        configs,
        Arc::new(SecureStore),
        Arc::new(connections::DesktopBrowser),
        observer,
    )
    .await;
    match started {
        Ok(manager) => {
            if let Err(error) = manager.serve_discovery().await {
                app.state::<Shell>().state().config_error = Some(error);
            }

            let _ = app.state::<Shell>().connections.set(manager);
        }
        Err(error) => {
            app.state::<Shell>().state().config_error = Some(format!("Connections: {error}"))
        }
    }
}
