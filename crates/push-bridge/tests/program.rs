//! The real program: what a person or the tray sees when it runs.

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
