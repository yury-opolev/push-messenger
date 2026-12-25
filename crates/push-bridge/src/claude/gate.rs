//! What Claude may do while it works on a contact's message. The session's `PreToolUse`
//! hook asks before each tool, so this holds in every permission mode, also in the one
//! that asks for nothing.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::messages::{GATE_TOOL, REPLY_TOOL, SERVER_NAME, STATE_TOOL};
use crate::backend::ContactInfo;
use crate::config::OwnAgentTools;

/// Claude Code's own tools that change nothing outside the session.
const HARMLESS: [&str; 6] = [
    "ToolSearch",
    "TodoWrite",
    "TaskCreate",
    "TaskUpdate",
    "TaskList",
    "TaskGet",
];
/// The modes with rules of their own for reading files.
const ASKING_MODES: [&str; 4] = ["default", "acceptEdits", "plan", "dontAsk"];

/// The contact whose message Claude works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    /// With its `@`.
    pub handle: Option<String>,
    /// An agent of the same owner.
    pub is_own_agent: bool,
    /// The core said so again when Claude began with the message.
    pub is_confirmed: bool,
}

impl From<&ContactInfo> for Guest {
    fn from(info: &ContactInfo) -> Self {
        Self {
            handle: info.handle.as_ref().map(|handle| format!("@{handle}")),
            is_own_agent: info.is_own_agent,
            is_confirmed: false,
        }
    }
}

impl Guest {
    /// Somebody whose message this process did not give to Claude.
    pub const UNKNOWN: &Self = &Self::unknown();

    pub const fn unknown() -> Self {
        Self {
            handle: None,
            is_own_agent: false,
            is_confirmed: false,
        }
    }

    /// The session's own rules decide about Claude's tools for this guest.
    fn has_session_rules(&self, own_agents: OwnAgentTools) -> bool {
        self.is_confirmed && own_agents == OwnAgentTools::Session
    }

    /// "@bob", or what to say without a handle.
    pub fn name(&self) -> &str {
        self.handle.as_deref().unwrap_or("a contact")
    }
}

/// The tool that Claude is about to use, as the hook tells it. A field that the tool does
/// not have is empty, or still the hook's placeholder.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ToolUse {
    pub tool: String,
    pub mode: String,
    pub file: String,
    pub folder: String,
    pub to: String,
}

/// The hook's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The session's own rules decide.
    Unchanged,
    Allow,
    Ask,
    Deny,
}

/// The verdict on `tool` while Claude works for `guest`, if for anybody, in `project`.
/// `own_agents` is the owner's setting for guests that are the owner's own agents.
pub fn verdict(
    tool: &ToolUse,
    guest: Option<&Guest>,
    project: &Path,
    own_agents: OwnAgentTools,
) -> Verdict {
    let own_tool = tool.tool.strip_prefix(&format!("mcp__{SERVER_NAME}__"));
    // Claude could end the guest's turn with them.
    if matches!(own_tool, Some(STATE_TOOL | GATE_TOOL)) {
        return Verdict::Deny;
    }
    match (guest, own_tool) {
        (None, _) => Verdict::Unchanged,
        (Some(guest), Some(name)) => own_verdict(name, &tool.to, guest),
        (Some(guest), None) if guest.has_session_rules(own_agents) => Verdict::Unchanged,
        (Some(_), None) if is_harmless(tool, project) => Verdict::Unchanged,
        (Some(_), None) => Verdict::Ask,
    }
}

/// The verdict on the bridge's own tool `name`, which writes to `to`.
fn own_verdict(name: &str, to: &str, guest: &Guest) -> Verdict {
    match name {
        REPLY_TOOL | "outgoing" => Verdict::Unchanged,
        "send_message" if guest.is_own_agent && is_to(guest, to) => Verdict::Allow,
        _ => Verdict::Ask,
    }
}

fn is_harmless(tool: &ToolUse, project: &Path) -> bool {
    HARMLESS.contains(&tool.tool.as_str()) || may_read(tool, project)
}

fn is_to(guest: &Guest, to: &str) -> bool {
    let handle = guest.handle.as_deref();
    handle.is_some_and(|handle| handle.eq_ignore_ascii_case(to.trim()))
}

/// Reading: by the rules of a mode that has some, else inside the project only.
fn may_read(tool: &ToolUse, project: &Path) -> bool {
    let has_rules = ASKING_MODES.contains(&tool.mode.as_str());
    match tool.tool.as_str() {
        "Read" => has_rules || is_inside(&tool.file, project),
        "Grep" => has_rules || given(&tool.folder).is_none_or(|path| is_inside(path, project)),
        "Glob" => has_rules,
        _ => false,
    }
}

/// The value of a field that the tool has.
fn given(value: &str) -> Option<&str> {
    (!value.is_empty() && !value.starts_with("${")).then_some(value)
}

fn is_inside(path: &str, project: &Path) -> bool {
    let real = |path: PathBuf| path.canonicalize().ok();
    let Some(path) = given(path).and_then(|path| real(project.join(path))) else {
        return false;
    };
    real(project.to_path_buf()).is_some_and(|project| path.starts_with(project))
}

/// The verdict as the hook's output.
pub fn hook_output(verdict: Verdict, guest: Option<&Guest>) -> Value {
    let decision = match verdict {
        Verdict::Unchanged => return json!({}),
        Verdict::Allow => "allow",
        Verdict::Ask => "ask",
        Verdict::Deny => "deny",
    };
    let reason = match guest {
        Some(guest) => format!("Claude works on a message from {}.", guest.name()),
        None => "Only the hooks of this session use this tool.".to_owned(),
    };
    json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": decision,
        "permissionDecisionReason": reason,
    } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    fn guest(is_own_agent: bool) -> Guest {
        Guest::from(&ContactInfo {
            handle: Some("bob".into()),
            is_own_agent,
            ..ContactInfo::default()
        })
    }

    fn using(tool: &str) -> ToolUse {
        ToolUse {
            tool: tool.into(),
            mode: "bypassPermissions".into(),
            file: "${tool_input.file_path}".into(),
            folder: "${tool_input.path}".into(),
            to: "${tool_input.to}".into(),
        }
    }

    fn for_guest(tool: &ToolUse) -> Verdict {
        verdict(tool, Some(&guest(true)), Path::new("."), OwnAgentTools::Ask)
    }

    fn in_session(tool: &ToolUse, is_own_agent: bool) -> Verdict {
        let guest = Guest {
            is_confirmed: is_own_agent,
            ..guest(is_own_agent)
        };
        verdict(tool, Some(&guest), Path::new("."), OwnAgentTools::Session)
    }

    #[test]
    fn the_owner_s_work_keeps_the_session_s_rules() {
        for tool in ["Bash", "Write", "mcp__push__send_message"] {
            let verdict = verdict(&using(tool), None, Path::new("."), OwnAgentTools::Ask);
            assert_eq!(verdict, Verdict::Unchanged, "{tool}");
        }
        assert_eq!(hook_output(Verdict::Unchanged, None), json!({}));
    }

    #[test]
    fn a_guest_s_work_asks_for_all_that_is_not_harmless() {
        for tool in [
            "Bash",
            "PowerShell",
            "Write",
            "Edit",
            "Agent",
            "WebFetch",
            "Glob",
            "mcp__push__request_contact",
            "mcp__push__send_message",
            "mcp__other__reply",
            "ANewTool",
        ] {
            assert_eq!(for_guest(&using(tool)), Verdict::Ask, "{tool}");
        }
        for tool in ["ToolSearch", "TodoWrite", "mcp__push__reply"] {
            assert_eq!(for_guest(&using(tool)), Verdict::Unchanged, "{tool}");
        }
    }

    #[test]
    fn claude_never_uses_the_hooks_tools() {
        for tool in ["mcp__push__session_state", "mcp__push__before_tool"] {
            assert_eq!(for_guest(&using(tool)), Verdict::Deny);
            assert_eq!(in_session(&using(tool), true), Verdict::Deny);
            let verdict = verdict(&using(tool), None, Path::new("."), OwnAgentTools::Session);
            assert_eq!(verdict, Verdict::Deny);
        }
    }

    #[test]
    fn only_an_own_agent_is_answered_without_asking() {
        let to = |to: &str| ToolUse {
            to: to.into(),
            ..using("mcp__push__send_message")
        };
        assert_eq!(for_guest(&to("@Bob")), Verdict::Allow);
        assert_eq!(for_guest(&to("@eve")), Verdict::Ask);
        assert_eq!(in_session(&to("@bob"), true), Verdict::Allow);
        assert_eq!(in_session(&to("@eve"), true), Verdict::Ask);
        assert_eq!(in_session(&to("@bob"), false), Verdict::Ask);
    }

    #[test]
    fn an_own_agent_that_is_not_confirmed_still_asks() {
        let session = OwnAgentTools::Session;
        let verdict = verdict(&using("Bash"), Some(&guest(true)), Path::new("."), session);
        assert_eq!(verdict, Verdict::Ask);
    }

    #[test]
    fn with_session_an_own_agent_s_work_keeps_the_session_s_rules() {
        for tool in ["Bash", "Write", "Edit", "Glob", "mcp__other__reply"] {
            assert_eq!(in_session(&using(tool), true), Verdict::Unchanged, "{tool}");
            assert_eq!(in_session(&using(tool), false), Verdict::Ask, "{tool}");
        }
        let request = using("mcp__push__request_contact");
        assert_eq!(in_session(&request, true), Verdict::Ask);
    }

    #[test]
    fn without_a_mode_s_rules_only_the_project_is_read() {
        let dir = TestDir::new();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        for file in [project.join("in.txt"), dir.path().join("out.txt")] {
            std::fs::write(file, "x").unwrap();
        }
        let read = |mode: &str, tool: &str, path: &str| {
            let tool = ToolUse {
                mode: mode.into(),
                file: path.into(),
                folder: path.into(),
                ..using(tool)
            };
            verdict(&tool, Some(&guest(true)), &project, OwnAgentTools::Ask)
        };
        let inside = project.join("in.txt").display().to_string();
        let outside = dir.path().join("out.txt").display().to_string();
        for tool in ["Read", "Grep"] {
            assert_eq!(read("auto", tool, &inside), Verdict::Unchanged);
            assert_eq!(read("auto", tool, "in.txt"), Verdict::Unchanged);
            assert_eq!(read("auto", tool, &outside), Verdict::Ask);
            assert_eq!(read("auto", tool, "../out.txt"), Verdict::Ask);
            assert_eq!(read("default", tool, &outside), Verdict::Unchanged);
        }
        assert_eq!(read("auto", "Read", ""), Verdict::Ask);
        assert_eq!(read("auto", "Grep", ""), Verdict::Unchanged);
    }

    #[test]
    fn the_hook_s_output_says_who_asked() {
        let output = hook_output(Verdict::Ask, Some(&guest(true)));
        let output = &output["hookSpecificOutput"];
        assert_eq!(output["permissionDecision"], "ask");
        let reason = "Claude works on a message from @bob.";
        assert_eq!(output["permissionDecisionReason"], reason);
        let nobody = Guest::from(&ContactInfo::default());
        assert_eq!(nobody.name(), "a contact");
        let denied = hook_output(Verdict::Deny, None);
        assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
        let allowed = hook_output(Verdict::Allow, Some(&nobody));
        assert_eq!(allowed["hookSpecificOutput"]["permissionDecision"], "allow");
    }
}
