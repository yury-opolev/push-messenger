//! The tools endpoint of one bridge run.

use std::path::Path;

use push_bridge_control::instance_id;
use push_bridge_control::transport::Listener;

use super::endpoint::{ActionSink, ToolsServer};
use super::{endpoint_text, new_token, tools_endpoint};
use crate::coda::ToolsLink;
use crate::coda::mcp_config::MCP_DIR;

/// The tools endpoint while it serves (spec 2026-11-09 proactive agents §8).
pub struct Tools {
    /// What Coda's `.mcp.json` gets.
    pub link: ToolsLink,
    /// Where its actions go: each bridge run attaches its backend events.
    pub sink: ActionSink,
    pub serving: tokio::task::JoinHandle<()>,
}

/// Binds the tools endpoint with a fresh token and serves it; without it (no endpoint,
/// or it is taken) Coda gets no tools and stays owner-only.
pub fn serve_tools(dir: &Path) -> Option<Tools> {
    let Some(endpoint) = tools_endpoint(&instance_id(dir)) else {
        tracing::warn!(event = "tools_unavailable", reason = "no_runtime_dir");
        return None;
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            tracing::warn!(event = "tools_unavailable", reason = "no_exe", kind = ?error.kind());
            return None;
        }
    };
    let listener = match Listener::bind(&endpoint) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::warn!(event = "tools_unavailable", kind = ?error.kind());
            return None;
        }
    };
    let token = new_token();
    let sink = ActionSink::new();
    let serving = ToolsServer::new(&token, sink.clone()).serve(listener);
    tracing::info!(event = "tools_listening");
    Some(Tools {
        link: ToolsLink {
            endpoint: endpoint_text(&endpoint),
            token,
            exe,
            dir: dir.join(MCP_DIR),
        },
        sink,
        serving,
    })
}
