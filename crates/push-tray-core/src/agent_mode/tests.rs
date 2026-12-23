use super::*;
use crate::agent_setup::tests::{Fake, NEVER_ENDS, NOTHING};
use crate::menu::{self, tests::view};
use crate::state::AgentState;
use crate::test_dir::TestDir;

const LONG: Duration = Duration::from_secs(30);
const YOLO: ModeSetting = ModeSetting {
    mode: DefaultMode::Yolo,
    own_agents: true,
};

fn read_text(text: &str) -> Option<ModeSetting> {
    let dir = TestDir::new();
    std::fs::write(dir.path().join("config.json"), text).unwrap();
    read(dir.path())
}

#[test]
fn the_setting_is_read_from_the_configuration_of_coda() {
    let chosen = r#"{"backend":"coda","default_permission_mode":"bypassPermissions","own_agents_in_bypass":true}"#;
    assert_eq!(read_text(chosen), Some(YOLO));
    assert_eq!(read_text(&format!("\u{feff}{chosen}")), Some(YOLO));
    let left_out = read_text(r#"{"backend":"coda"}"#);
    assert_eq!(left_out, Some(ModeSetting::default()));
    let unknown = r#"{"backend":"coda","default_permission_mode":"other"}"#;
    for text in [unknown, r#"{"backend":"claude"}"#, "{}", "no json"] {
        assert_eq!(read_text(text), None, "{text}");
    }
    assert_eq!(read(TestDir::new().path()), None);
    let long = format!("{chosen}{}", " ".repeat(65_536));
    assert_eq!(read_text(&long), None);
}

#[test]
fn the_page_reads_and_sends_the_same_names() {
    let json = serde_json::json!({"mode": "bypassPermissions", "ownAgents": true});
    assert_eq!(serde_json::to_value(YOLO).unwrap(), json);
    assert_eq!(serde_json::from_value::<ModeSetting>(json).unwrap(), YOLO);
}

#[test]
fn the_bridge_gets_the_setting_on_standard_input() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NOTHING, r#"{"ok":true}"#);
    assert_eq!(set(&fake.exe, dir.path(), YOLO, LONG), Ok(()));
    let arguments = fake.read("args.txt");
    assert!(arguments.contains("set-mode"), "{arguments}");
    assert!(arguments.contains(&dir.path().display().to_string()));
    let input: Value = serde_json::from_str(fake.read("stdin.txt").trim()).unwrap();
    let expected = serde_json::json!({
        "default_permission_mode": "bypassPermissions",
        "own_agents_in_bypass": true,
    });
    assert_eq!(input, expected);
}

#[test]
fn a_refusal_is_told_in_words() {
    let table = [
        (
            r#"{"ok":false,"code":"bad_config"}"#,
            "config.json is not valid",
        ),
        (r#"{"ok":false,"code":"not_coda"}"#, "Only Coda"),
        (r#"{"ok":false,"code":"failed"}"#, GENERAL),
        ("unknown command", GENERAL),
    ];
    for (answer, words) in table {
        let dir = TestDir::new();
        let fake = Fake::new(&dir, &NOTHING, answer);
        let error = set(&fake.exe, dir.path(), YOLO, LONG).unwrap_err();
        assert!(error.contains(words), "{answer}: {error}");
    }
}

#[test]
fn a_bridge_that_is_missing_or_never_answers_is_a_failure() {
    let dir = TestDir::new();
    let missing = dir.path().join("missing");
    let failed = Err(GENERAL.to_owned());
    assert_eq!(set(&missing, dir.path(), YOLO, LONG), failed);
    let fake = Fake::new(&dir, &NEVER_ENDS, "");
    let short = Duration::from_millis(300);
    assert_eq!(set(&fake.exe, dir.path(), YOLO, short), failed);
}

#[test]
fn an_agent_in_yolo_has_a_sign_everywhere_while_its_bridge_says_so() {
    let mut coda = view("coda", AgentState::Idle, true);
    let is_shown = |coda: &InstanceView| {
        let now = 0;
        let row = crate::window::window_view(std::slice::from_ref(coda), Default::default());
        let page = crate::window::agent_view(coda, None, now);
        let tooltip = menu::tooltip(std::slice::from_ref(coda)).contains("coda (yolo): ");
        [
            row.agents[0].yolo,
            page.settings.yolo,
            tooltip,
            is_in_yolo(coda),
        ]
    };
    assert_eq!(is_shown(&coda), [false; 4]);
    coda.status = Some(push_bridge_control::Status {
        approvals_off: true,
        ..Default::default()
    });
    assert_eq!(is_shown(&coda), [true; 4]);
    coda.connected = false;
    assert_eq!(is_shown(&coda), [false; 4], "what it said last may be old");
}

#[test]
fn a_restart_is_due_while_the_bridge_runs_with_an_older_configuration() {
    let dir = TestDir::new();
    let mut coda = view("coda", AgentState::Idle, true);
    coda.dir = dir.path().to_path_buf();
    let started = |started_at: i64| {
        Some(push_bridge_control::Status {
            started_at,
            ..Default::default()
        })
    };
    coda.status = started(1);
    assert!(!is_restart_due(&coda), "there is no file");
    std::fs::write(dir.path().join("config.json"), "{}").unwrap();
    assert!(is_restart_due(&coda));
    coda.connected = false;
    assert!(!is_restart_due(&coda), "it is not known what runs");
    coda.connected = true;
    for other in [None, started(0), started(i64::MAX)] {
        coda.status = other;
        assert!(!is_restart_due(&coda));
    }
}
