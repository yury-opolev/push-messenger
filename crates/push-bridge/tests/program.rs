//! The real program: what a person or a control client sees when it runs.

use std::io::Write;
use std::process::{Command, Output, Stdio};

/// Runs the program with `input` on standard input and no code in the environment.
fn run(arguments: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_push-agent-bridge"))
        .args(arguments)
        .env_remove("PUSH_AGENT_ENROLL_CODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A program that reads no input may have ended already.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn enroll_without_a_code_says_how_to_give_one() {
    let output = run(&["enroll"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim_end(),
        "push-agent-bridge: enroll needs a code: --code <code>, --code - or PUSH_AGENT_ENROLL_CODE"
    );
}

/// A folder that is not there yet.
fn new_folder() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pbp-{}", uuid::Uuid::new_v4()))
}

#[test]
fn setup_with_broken_input_answers_and_leaves_no_file() {
    let dir = new_folder();
    let output = run(&["--dir", dir.to_str().unwrap(), "setup"], "{\"server\":");
    assert_eq!(output.status.code(), Some(1));
    let line = String::from_utf8(output.stdout).unwrap();
    assert_eq!(line.lines().count(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap(),
        serde_json::json!({"ok": false, "code": "bad_request"})
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim_end(),
        "push-agent-bridge: setup failed"
    );
    assert!(!dir.exists());
}

/// `enroll` with a key file against a server, with the code on standard input.
#[tokio::test(flavor = "multi_thread")]
async fn enroll_with_the_code_on_standard_input_stores_the_agent() {
    let server = push_sdk::testing::FakeAuth::start().await;
    let dir = new_folder();
    std::fs::create_dir_all(&dir).unwrap();
    let config = serde_json::json!({
        "api_url": server.url,
        "key": {"name": "push-messenger-agent-test", "storage": "software-file"},
        "backend": "echo",
    });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();

    let folder = dir.to_str().unwrap().to_owned();
    let output = tokio::task::spawn_blocking(move || {
        run(&["--dir", &folder, "enroll", "--code", "-"], "GOODCODE\r\n")
    })
    .await
    .unwrap();

    let printed = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{printed}");
    let start = format!("Enrolled as {}; device {}.", server.user, server.device);
    assert!(printed.starts_with(&start), "{printed}");
    let state = std::fs::read_to_string(dir.join("state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&state).unwrap();
    assert_eq!(state["enrolled_user_id"], server.user.to_string());
    let bodies = server.agent_key_bodies.lock().unwrap().clone();
    assert_eq!(bodies[0]["enrollment_code"], "GOODCODE");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn set_mode_writes_the_mode_or_says_why_not() {
    let dir = new_folder();
    std::fs::create_dir_all(dir.join("root")).unwrap();
    let folder = dir.to_str().unwrap();
    let yolo = r#"{"default_permission_mode":"bypassPermissions","own_agents_in_bypass":true}"#;
    let refused = run(&["--dir", folder, "set-mode"], yolo);
    assert_eq!(refused.status.code(), Some(1), "no configuration yet");
    let line = String::from_utf8(refused.stdout).unwrap();
    assert_eq!(line.trim_end(), r#"{"code":"bad_config","ok":false}"#);

    let config = serde_json::json!({
        "api_url": "https://push.example",
        "backend": "coda",
        "coda": {"exe": "coda"},
        "roots": [dir.join("root")],
        "default_folder": dir.join("root"),
    });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let done = run(&["--dir", folder, "set-mode"], yolo);
    assert_eq!(done.status.code(), Some(0));
    let line = String::from_utf8(done.stdout).unwrap();
    assert_eq!(line.trim_end(), r#"{"ok":true}"#);
    let written = std::fs::read_to_string(dir.join("config.json")).unwrap();
    let written: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(written["default_permission_mode"], "bypassPermissions");
    assert_eq!(written["own_agents_in_bypass"], true);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn set_own_agent_tools_writes_the_setting_and_warns_about_session() {
    let dir = new_folder();
    std::fs::create_dir_all(&dir).unwrap();
    let config = serde_json::json!({ "api_url": "https://push.example", "backend": "claude" });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let folder = dir.to_str().unwrap();
    for (setting, warns) in [("session", true), ("ask", false)] {
        let request = serde_json::json!({ "own_agent_tools": setting }).to_string();
        let done = run(&["--dir", folder, "set-own-agent-tools"], &request);
        assert_eq!(done.status.code(), Some(0));
        let line = String::from_utf8(done.stdout).unwrap();
        assert_eq!(line.trim_end(), r#"{"ok":true}"#);
        let warning = String::from_utf8(done.stderr).unwrap();
        assert_eq!(warning.contains("Warning:"), warns, "{warning}");
        let written = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert_eq!(written.contains("own_agent_tools"), warns, "{written}");
    }
    let refused = run(&["--dir", folder, "set-own-agent-tools"], "{}");
    assert_eq!(refused.status.code(), Some(1));
    let line = String::from_utf8(refused.stdout).unwrap();
    assert_eq!(line.trim_end(), r#"{"code":"bad_request","ok":false}"#);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `computer` prints one JSON object. The server is not there, so no key is made and no browser
/// opens.
#[test]
fn computer_commands_print_one_json_object_with_a_stable_code() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let dir = std::env::temp_dir().join(format!("push-computer-{}", uuid::Uuid::new_v4()));
    let run = |arguments: &[&str]| {
        let mut program = Command::new(env!("CARGO_BIN_EXE_push-agent-bridge"))
            .arg("--dir")
            .arg(&dir)
            .arg("computer")
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _ = program.stdin.take().unwrap().write_all(b"typed\n");
        let output = program.wait_with_output().unwrap();
        let line = String::from_utf8(output.stdout).unwrap();
        assert_eq!(line.trim_end().lines().count(), 1, "{line}");
        let answer: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(output.status.success(), answer["ok"] == true, "{answer}");
        answer
    };
    let away = "http://127.0.0.1:1";
    assert_eq!(run(&["status", "--server", away])["connected"], false);
    assert_eq!(run(&["connect", "--server", away])["code"], "unreachable");
    let typed = ["connect", "--code", "-", "--name", "Desk", "--server", away];
    assert_eq!(run(&typed)["code"], "unreachable");
    let bad = run(&["connect", "--server", "http://chat.example.com"]);
    assert_eq!(bad["code"], "bad_server");
    // Nothing to end. Only Windows has the key storage that says so.
    let ended = run(&["disconnect", "--delete-key", "--server", away]);
    assert_eq!(ended["ok"], cfg!(windows), "{ended}");
    let _ = std::fs::remove_dir_all(&dir);
}
