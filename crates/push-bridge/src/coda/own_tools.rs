//! Which tools in Coda are certainly the bridge's own, and whom its `send_message` writes
//! to. Coda gives a tool the name `mcp__<server>_<tool>`, and the project's `.mcp.json` can
//! replace the server `push` with another one. A message to it would leave without a card,
//! for somebody the bridge does not know. So no server but the bridge's may be able to
//! have the tool's name, both when Coda started (it keeps the servers it read then) and
//! now.

use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value};

use super::mcp_config::{MCP_FILE, ToolsLink, push_server};
use crate::actions::Target;
use crate::backend::RequestKind;
use crate::tools::mcp::SERVER_NAME;

/// What stands before each MCP tool's name.
const PREFIX: &str = "mcp__";
/// `<server>_<tool>` of the bridge's `send_message`, and as older versions of Coda had it.
const SEND_MESSAGE: [&str; 2] = ["push_send_message", "push__send_message"];

/// The input of `send_message`, whole: a field too many, too few or twice is an error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageInput {
    to: String,
    #[serde(rename = "text")]
    _text: String,
}

/// The bridge's tools in one Coda process.
pub(super) struct OwnTools {
    link: ToolsLink,
    /// The project's own `.mcp.json`.
    project_file: PathBuf,
}

impl OwnTools {
    /// For the process that starts in `folder` now; `None` when another server can have
    /// the name of the bridge's tool.
    pub(super) fn of_process(link: &ToolsLink, folder: &Path) -> Option<Self> {
        let tools = Self {
            link: link.clone(),
            project_file: folder.join(MCP_FILE),
        };
        tools.are_alone().then_some(tools)
    }

    /// The handle that `request` writes to with the bridge's `send_message`.
    pub(super) fn message_recipient(&self, request: &RequestKind) -> Option<String> {
        let RequestKind::Permission { tool, preview } = request else {
            return None;
        };
        let name = tool.strip_prefix(PREFIX)?;
        if !SEND_MESSAGE.contains(&name) {
            return None;
        }
        let handle = handle_in(preview)?;
        self.are_alone().then_some(handle)
    }

    /// Whether `push` is the bridge's and no other server can have its tool's name. A file
    /// that cannot be read says nothing, so then it is not certain.
    fn are_alone(&self) -> bool {
        let user_file = self.link.dir.join(MCP_FILE);
        let (Ok(mut user), Ok(project)) = (servers(&user_file), servers(&self.project_file)) else {
            return false;
        };
        let own = user.remove(SERVER_NAME);
        let is_own = own == Some(push_server(&self.link));
        is_own && !user.keys().chain(project.keys()).any(|name| is_like(name))
    }
}

/// The handle in the input of `send_message`, read as the action itself reads it.
fn handle_in(input: &str) -> Option<String> {
    // A list would do for the fields as well.
    if !input.trim_start().starts_with('{') {
        return None;
    }
    let input: MessageInput = serde_json::from_str(input).ok()?;
    match input.to.parse() {
        Ok(Target::Handle(handle)) => Some(handle),
        _ => None,
    }
}

/// Whether a tool of the server `name` can be called what the bridge's is. Coda writes
/// `_` for each character that a tool's name cannot have.
fn is_like(name: &str) -> bool {
    let is_kept = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '_' | '-');
    let shown = name.chars().map(|c| if is_kept(c) { c } else { '_' });
    let start: String = shown.chain(['_']).collect();
    SEND_MESSAGE.iter().any(|tool| tool.starts_with(&start))
}

/// The servers in `file`; none when it does not exist.
fn servers(file: &Path) -> io::Result<Map<String, Value>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(error),
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let document: Map<String, Value> = serde_json::from_str(text)?;
    match document.get("mcpServers") {
        None => Ok(Map::new()),
        Some(Value::Object(servers)) => Ok(servers.clone()),
        Some(_) => Err(io::ErrorKind::InvalidData.into()),
    }
}

#[cfg(test)]
mod tests;
