//! The tools endpoint of one bridge run.

use std::io;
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
    match open(dir) {
        Ok(tools) => {
            tracing::info!(event = "tools_listening");
            Some(tools)
        }
        Err(error) => {
            tracing::warn!(event = "tools_unavailable", kind = ?error.kind());
            None
        }
    }
}

fn open(dir: &Path) -> io::Result<Tools> {
    // None on Unix without a runtime folder.
    let endpoint = tools_endpoint(&instance_id(dir)).ok_or(io::ErrorKind::NotFound)?;
    let exe = std::env::current_exe()?;
    let listener = Listener::bind(&endpoint)?;
    let (token, sink) = (new_token(), ActionSink::new());
    Ok(Tools {
        serving: ToolsServer::new(&token, sink.clone()).serve(listener),
        link: ToolsLink {
            endpoint: endpoint_text(&endpoint),
            token,
            exe,
            dir: dir.join(MCP_DIR),
        },
        sink,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[tokio::test]
    async fn one_bridge_in_a_folder_has_the_endpoint() {
        let dir = TestDir::new();
        let first = serve_tools(dir.path());
        assert!(serve_tools(dir.path()).is_none(), "it is taken");
        // A machine without a runtime folder has none.
        let has_place = tools_endpoint(&instance_id(dir.path())).is_some();
        assert_eq!(first.is_some(), has_place);
        if let Some(tools) = first {
            assert_eq!(tools.link.dir, dir.path().join(MCP_DIR));
            tools.serving.abort();
        }
    }
}
