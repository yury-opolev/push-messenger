//! The Coda backend: drives `coda serve` over stdio with JSON-RPC 2.0 and LSP-style
//! Content-Length framing.

pub mod backend;
pub mod frame;
pub mod framing;
pub mod mcp_config;
mod own_tools;
pub mod removed_env;
pub mod rpc;
mod start_goal;
#[doc(hidden)]
pub mod testing;

pub use backend::{CodaBackend, Launcher, ProcessLauncher, Spawned};
pub use mcp_config::ToolsLink;
