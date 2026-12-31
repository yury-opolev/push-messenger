//! The Claude backend: one Claude Code session, open in a terminal, as the agent.
//!
//! Every other backend is a program that the bridge starts. Here it is the other way
//! round: Claude Code starts `push-agent-bridge claude-channel` as an MCP server and the
//! two talk over the server's standard input and output. The server is a *channel*
//! (<https://code.claude.com/docs/en/channels-reference>): it may push messages into the
//! session, and it may pass on the session's permission questions.
//!
//! - [`messages`]: the JSON of the channel.
//! - [`channel`]: the server on standard input and output.
//! - [`backend`]: [`ClaudeBackend`], the owner's texts in and Claude's replies out.
//! - [`gate`]: what Claude may do for a message of another agent or person.
//! - `work`: whose message Claude works on.
//!
//! Claude Code marks a message that arrives while Claude works as untrusted, and Claude
//! does not act on it. So the backend holds the owner's text until Claude is idle.

pub mod backend;
pub mod channel;
pub mod gate;
pub mod messages;
mod work;

pub use backend::ClaudeBackend;
pub use channel::{Channel, FromClaude, PermissionQuestion};

/// The name in replies, `/status` and a control client.
pub const NAME: &str = "Claude";
