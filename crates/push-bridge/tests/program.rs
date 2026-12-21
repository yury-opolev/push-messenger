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
