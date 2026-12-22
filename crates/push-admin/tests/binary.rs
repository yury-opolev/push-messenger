//! The `push-admin` binary: its exit code and what it prints, with no server to call.

use std::process::Command;

fn push_admin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_push-admin"));
    for name in [
        "PUSH_ADMIN_URL",
        "PUSH_ADMIN_TOKEN",
        "PUSH_ADMIN_ENTRA_TOKEN",
    ] {
        command.env_remove(name);
    }
    command
}

#[test]
fn help_prints_the_usage_and_succeeds() {
    let output = push_admin().arg("--help").output().unwrap();

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(printed.contains("push-admin"), "{printed}");
}

#[test]
fn an_unknown_command_exits_with_the_usage_code() {
    let output = push_admin().arg("frobnicate").output().unwrap();

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.starts_with("push-admin: "), "{error}");
}

#[test]
fn a_command_without_a_server_exits_with_the_setup_code_naming_the_variable() {
    let output = push_admin().args(["audit", "status"]).output().unwrap();

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("PUSH_ADMIN_URL"), "{error}");
}
