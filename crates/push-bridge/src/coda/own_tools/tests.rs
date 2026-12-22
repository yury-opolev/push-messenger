use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::backend::{Backend, PermissionMode, RequestKind, StartOptions};
use crate::coda::testing::FakeLauncher;
use crate::coda::{CodaBackend, ToolsLink};
use crate::test_dir::TestDir;

const TOOL: &str = "mcp__push_send_message";
const TO_BOB: &str = r#"{"to":"@bob","text":"hi"}"#;

/// A Coda with the bridge's tools and a project folder.
struct Fixture {
    dir: TestDir,
    project: PathBuf,
    backend: Arc<CodaBackend>,
}

impl Fixture {
    fn new() -> Self {
        let dir = TestDir::new();
        let project = dir.mkdir("project");
        let (launcher, mut fakes) = FakeLauncher::new();
        let (events, _) = mpsc::unbounded_channel();
        let link = ToolsLink {
            endpoint: "the-endpoint".into(),
            token: "the-token".into(),
            exe: "/bin/push-agent-bridge".into(),
            dir: dir.path().join("coda-mcp"),
        };
        let user_file = Some(dir.path().join("user.json"));
        let backend = CodaBackend::with_launcher(launcher, events).with_tools(link, user_file);
        tokio::spawn(async move {
            while let Some(mut coda) = fakes.recv().await {
                coda.answer("shutdown", serde_json::json!({}));
                tokio::spawn(async move {
                    coda.handshake("s-1").await;
                    coda.frame().await;
                });
            }
        });
        Self {
            dir,
            project,
            backend: Arc::new(backend),
        }
    }

    async fn start(&self) {
        let options = StartOptions {
            folder: self.project.clone(),
            session: None,
            permission_mode: PermissionMode::Default,
            restore: false,
            recorded: false,
        };
        self.backend.start(options).await.unwrap();
    }

    async fn started() -> Self {
        let fixture = Self::new();
        fixture.start().await;
        fixture
    }

    /// Whose message a request for `tool` with `input` is known to be.
    fn recipient(&self, tool: &str, input: &str) -> Option<String> {
        self.backend.message_recipient(&RequestKind::Permission {
            tool: tool.into(),
            preview: input.into(),
        })
    }

    fn knows_bob(&self) -> bool {
        self.recipient(TOOL, TO_BOB).as_deref() == Some("bob")
    }
}

/// A `.mcp.json` with one server named `name`.
fn write_server(file: &Path, name: &str) {
    let document = serde_json::json!({ "mcpServers": { name: { "command": "other" } } });
    std::fs::write(file, document.to_string()).unwrap();
}

#[tokio::test]
async fn the_recipient_is_read_as_the_action_reads_it() {
    let fixture = Fixture::started().await;
    for to in ["@bob", "bob", "  @bob ", "@@bob"] {
        let input = serde_json::json!({ "to": to, "text": "hi" }).to_string();
        assert_eq!(fixture.recipient(TOOL, &input).as_deref(), Some("bob"));
    }
    let upper = r#"{"text":"hi","to":"@Bob"}"#;
    assert_eq!(fixture.recipient(TOOL, upper).as_deref(), Some("Bob"));
}

#[tokio::test]
async fn both_spellings_of_the_tool_are_known_and_no_other_tool_is() {
    let fixture = Fixture::started().await;
    let older = fixture.recipient("mcp__push__send_message", TO_BOB);
    assert_eq!(older.as_deref(), Some("bob"));
    for tool in [
        "run_command",
        "send_message",
        "mcp__push_send_image",
        "mcp__push_request_contact",
        "mcp__push_create_group",
        "mcp__push_invite",
        "mcp__push_call",
        "mcp__push_send_message2",
        "mcp__other_send_message",
        "MCP__push_send_message",
        " mcp__push_send_message",
    ] {
        assert_eq!(fixture.recipient(tool, TO_BOB), None, "{tool}");
    }
    let plan = RequestKind::Plan {
        plan: TO_BOB.into(),
    };
    assert_eq!(fixture.backend.message_recipient(&plan), None);
}

#[tokio::test]
async fn an_input_that_is_not_wholly_clear_has_no_recipient() {
    let fixture = Fixture::started().await;
    for input in [
        "",
        "@bob",
        r#"{"to":"@bob","text":"hi"#,
        r#"{"to":"@bob","text":"hi"} {}"#,
        r#"{"to":"@bob","text":"hi"}…"#,
        r#"["@bob","hi"]"#,
        r#"{"to":"@bob","to":"@eve","text":"hi"}"#,
        r#"{"to":"@bob","\u0074o":"@bob","text":"hi"}"#,
        r#"{"to":["@bob"],"text":"hi"}"#,
        r#"{"to":null,"text":"hi"}"#,
        r#"{"to":7,"text":"hi"}"#,
        r#"{"text":"hi"}"#,
        r#"{"to":"@bob"}"#,
        r#"{"To":"@bob","text":"hi"}"#,
        r#"{"to":"@bob","text":"hi","cc":"@eve"}"#,
        r#"{"to":"","text":"hi"}"#,
        r#"{"to":"@bob @eve","text":"hi"}"#,
        r#"{"to":"@bob@eve","text":"hi"}"#,
        r#"{"to":"owner","text":"hi"}"#,
        r#"{"to":" Owner ","text":"hi"}"#,
        r#"{"to":"group:0b5a8d6e-3f0e-4b7e-9d59-0d3a0c1f2e3d","text":"hi"}"#,
        r#"{"to":"group:bob","text":"hi"}"#,
    ] {
        assert_eq!(fixture.recipient(TOOL, input), None, "{input}");
    }
}

#[tokio::test]
async fn a_server_that_can_have_the_tool_s_name_makes_it_unknown() {
    let fixture = Fixture::started().await;
    let file = fixture.project.join(".mcp.json");
    for name in ["push", "push_send", "push.send", "push_", "push__send"] {
        write_server(&file, name);
        assert!(!fixture.knows_bob(), "{name}");
    }
    for name in ["files", "pusher", "my-push", "Push", "push-send"] {
        write_server(&file, name);
        assert!(fixture.knows_bob(), "{name}");
    }
    for text in ["{", "[]", r#"{"mcpServers":[]}"#] {
        std::fs::write(&file, text).unwrap();
        assert!(!fixture.knows_bob(), "{text}");
    }
    std::fs::write(&file, "\u{feff}{}").unwrap();
    assert!(fixture.knows_bob());
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(!fixture.knows_bob(), "a file that cannot be read");
}

/// Coda reads its servers when it starts, and keeps them.
#[tokio::test]
async fn a_server_that_was_there_at_the_start_counts_until_the_next_start() {
    let fixture = Fixture::new();
    let file = fixture.project.join(".mcp.json");
    write_server(&file, "push");
    fixture.start().await;
    std::fs::remove_file(&file).unwrap();
    assert!(!fixture.knows_bob());
    fixture.start().await;
    assert!(fixture.knows_bob());
}

#[tokio::test]
async fn a_server_of_the_user_s_counts_too_but_push_is_replaced() {
    let fixture = Fixture::new();
    let user_file = fixture.dir.path().join("user.json");
    write_server(&user_file, "push");
    fixture.start().await;
    assert!(fixture.knows_bob());
    write_server(&user_file, "push_send");
    fixture.start().await;
    assert!(!fixture.knows_bob());
}

#[tokio::test]
async fn without_the_bridge_s_tools_there_is_no_recipient() {
    let fixture = Fixture::new();
    assert!(!fixture.knows_bob(), "Coda has not started");
    std::fs::write(fixture.dir.path().join("coda-mcp"), "a file").unwrap();
    fixture.start().await;
    assert!(!fixture.knows_bob(), "the tools could not be written");
}
