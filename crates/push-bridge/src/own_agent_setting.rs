//! `set-own-agent-tools`: changes in `config.json` who decides about Claude's tools while it
//! works on a message of the owner's own agent. As with `set-mode`, there is no way to it
//! from the chat.

use std::io::BufRead;
use std::path::Path;

use serde::Deserialize;

use crate::config::{BackendKind, Config, FILE_NAME, OwnAgentTools};
use crate::mode_setting::{ModeProblem, read};
use crate::setup::write_config;

/// What a person reads when they choose [`OwnAgentTools::Session`].
pub const WARNING: &str = "\
Warning: from the next start on, nobody asks you before Claude uses a tool for a message of
your own agents, unless the session's permission mode asks. With approvals off
(bypassPermissions), text from another computer can run commands on this one. If the other
agent is tricked, for example by a web page, this computer is exposed too. With approvals off,
Claude can also change these rules and files, for everybody and for good.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    own_agent_tools: OwnAgentTools,
}

/// Writes the setting on `input` to the `config.json` of `dir`, and returns it. A running
/// session keeps the one it started with.
pub fn run(dir: &Path, input: &mut dyn BufRead) -> Result<OwnAgentTools, ModeProblem> {
    let setting: Setting = read(input).ok_or(ModeProblem::BadRequest)?;
    let loaded = Config::load(&dir.join(FILE_NAME));
    let mut config = loaded.map_err(|_| ModeProblem::BadConfig)?;
    if config.backend != BackendKind::Claude {
        return Err(ModeProblem::NotClaude);
    }
    config.own_agent_tools = setting.own_agent_tools;
    config.validate().map_err(|_| ModeProblem::BadConfig)?;
    write_config(dir, &config).map_err(|_| ModeProblem::Failed)?;
    Ok(setting.own_agent_tools)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::test_dir::TestDir;

    const SESSION: &str = r#"{"own_agent_tools":"session"}"#;

    fn folder(backend: &str) -> TestDir {
        let dir = TestDir::new();
        let config = json!({
            "api_url": "https://push.example",
            "key": {"name": "agent"},
            "backend": backend,
        });
        std::fs::write(dir.path().join(FILE_NAME), config.to_string()).unwrap();
        dir
    }

    fn set(dir: &TestDir, text: &str) -> Result<OwnAgentTools, ModeProblem> {
        run(dir.path(), &mut text.as_bytes())
    }

    fn config(dir: &TestDir) -> Config {
        Config::load(&dir.path().join(FILE_NAME)).unwrap()
    }

    #[test]
    fn the_setting_changes_and_everything_else_stays() {
        let dir = folder("claude");
        let before = config(&dir);
        assert_eq!(set(&dir, SESSION), Ok(OwnAgentTools::Session));
        let mut expected = before.clone();
        expected.own_agent_tools = OwnAgentTools::Session;
        assert_eq!(config(&dir), expected);
        let back = r#"{"own_agent_tools":"ask"}"#;
        assert_eq!(set(&dir, back), Ok(OwnAgentTools::Ask));
        assert_eq!(config(&dir), before);
    }

    #[test]
    fn a_wrong_request_or_another_agent_changes_nothing() {
        let dir = folder("claude");
        let extra = SESSION.replace('}', r#","api_url":"https://other.example"}"#);
        for text in ["", "{}", r#"{"own_agent_tools":"always"}"#, &extra] {
            assert_eq!(set(&dir, text), Err(ModeProblem::BadRequest), "{text}");
        }
        assert_eq!(config(&dir).own_agent_tools, OwnAgentTools::Ask);
        assert_eq!(set(&folder("echo"), SESSION), Err(ModeProblem::NotClaude));
        assert_eq!(set(&TestDir::new(), SESSION), Err(ModeProblem::BadConfig));
    }
}
