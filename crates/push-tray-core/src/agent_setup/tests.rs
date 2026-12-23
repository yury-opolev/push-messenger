use super::*;
use crate::agent_mode::DefaultMode;
use crate::test_dir::TestDir;
use std::time::Instant;

const CODE: &str = "ONE-TIME-CODE-123";
const GENERIC: &str = "The agent could not be connected. Try again.";
const LONG: Duration = Duration::from_secs(30);

/// A program that records its arguments and what it reads, runs `extra`, and prints
/// `answer`.
pub(crate) struct Fake {
    pub(crate) exe: PathBuf,
    record: PathBuf,
}

impl Fake {
    pub(crate) fn new(dir: &TestDir, extra: &Extra, answer: &str) -> Self {
        let record = dir.mkdir("record");
        let exe = write_script(dir.path(), &record, extra, answer);
        Self { exe, record }
    }

    pub(crate) fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.record.join(file)).unwrap_or_default()
    }
}

/// What a fake program does besides recording, for each kind of system.
pub(crate) struct Extra {
    unix: &'static str,
    windows: &'static str,
}

pub(crate) const NOTHING: Extra = Extra {
    unix: "",
    windows: "",
};

/// Leaves a file in the folder it was given.
const LEAVES_A_FILE: Extra = Extra {
    unix: "echo x > \"$2/config.json\"",
    windows: "echo x > \"%~2\\config.json\"",
};

/// Never ends by itself.
pub(crate) const NEVER_ENDS: Extra = Extra {
    unix: "exec sleep 60",
    windows: "ping -n 60 127.0.0.1 >nul",
};

/// Ends, but leaves a program behind that keeps standard output open.
const LEAVES_A_CHILD: Extra = Extra {
    unix: "sleep 30 &",
    windows: "start /b ping -n 30 127.0.0.1",
};

/// More output than a pipe holds, after the answer.
const MUCH_OUTPUT: Extra = Extra {
    unix: "yes 0123456789012345678901234567890123456789 | head -c 400000",
    windows: "for /l %%i in (1,1,6000) do @echo 0123456789012345678901234567890123456789012345",
};

fn write_script(dir: &Path, record: &Path, extra: &Extra, answer: &str) -> PathBuf {
    let record = record.display();
    if cfg!(windows) {
        let path = dir.join("bridge.cmd");
        let print = if answer.is_empty() {
            String::new()
        } else {
            format!("echo {answer}\r\n")
        };
        let text = format!(
            "@echo off\r\necho %* > \"{record}\\args.txt\"\r\nfindstr \"^\" > \"{record}\\stdin.txt\"\r\n{print}{}\r\n",
            extra.windows
        );
        write_program(&path, &text);
        path
    } else {
        let path = dir.join("bridge.sh");
        let print = if answer.is_empty() {
            String::new()
        } else {
            format!("printf '%s\\n' '{answer}'\n")
        };
        let text = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{record}/args.txt'\ncat > '{record}/stdin.txt'\n{print}{}\n",
            extra.unix
        );
        write_program(&path, &text);
        path
    }
}

/// Has another program write the script. Linux refuses to start a file that is open for
/// writing, and a program that another test starts would hold this process's handle for a
/// moment. So this process never opens it.
#[cfg(unix)]
fn write_program(path: &Path, text: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut writer = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    input.write_all(text.as_bytes()).unwrap();
    drop(input);
    assert!(writer.wait().unwrap().success());
}

#[cfg(not(unix))]
fn write_program(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn form(name: &str) -> SetupForm {
    SetupForm {
        code: CODE.to_owned(),
        server: "https://chat.example.com".to_owned(),
        name: name.to_owned(),
        work_folder: std::env::temp_dir(),
        mode: ModeSetting {
            mode: DefaultMode::Plan,
            own_agents: false,
        },
        coda: "coda".to_owned(),
    }
}

fn failure(code: &str) -> String {
    format!(r#"{{"ok":false,"code":"{code}"}}"#)
}

fn run_with(extra: &Extra, answer: &str) -> (TestDir, Fake, Result<(PathBuf, String), String>) {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, extra, answer);
    let agents = dir.path().join("agents");
    let result = set_up(&fake.exe, &agents, &form("coda"), LONG);
    (dir, fake, result)
}

#[test]
fn a_bad_name_is_refused_before_a_folder_is_made() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NOTHING, &failure("failed"));
    let agents = dir.path().join("agents");
    let too_long = "a".repeat(33);
    for name in [
        "", "Coda", "1a", "-a", "a b", "a_b", "../x", "a/b", "é", &too_long, "con", "prn", "aux",
        "nul", "com1", "com9", "lpt1", "lpt9",
    ] {
        // The same names as `a_name_has_1_to_32_small_letters_digits_and_dashes` in
        // push-bridge's `setup/tests.rs`: change one list, change both.
        let result = set_up(&fake.exe, &agents, &form(name), LONG);
        assert_eq!(
            result,
            Err("Use 1 to 32 small letters, digits and dashes. Start with a letter.".to_owned()),
            "name {name:?}"
        );
    }
    assert!(!agents.exists());
    assert_eq!(fake.read("args.txt"), "", "the program never ran");
}

#[test]
fn the_good_names_of_the_bridge_are_good_here_too() {
    // The same names as `a_name_has_1_to_32_small_letters_digits_and_dashes` in
    // push-bridge's `setup/tests.rs`: change one list, change both.
    let longest = "a".repeat(32);
    for name in ["a", "coda-2", "com", "com10", "console", &longest] {
        let (_dir, _fake, result) = {
            let dir = TestDir::new();
            let fake = Fake::new(&dir, &NOTHING, r#"{"ok":true,"thumbprint":"T"}"#);
            let result = set_up(&fake.exe, &dir.path().join("agents"), &form(name), LONG);
            (dir, fake, result)
        };
        let ran = _fake.read("args.txt");
        assert!(result.is_ok(), "name {name}: {result:?}, ran with {ran:?}");
    }
}

/// Linux refuses to start a file that any process holds open for writing, and a program
/// that another thread starts holds what this process has open for a moment.
#[cfg(unix)]
#[test]
fn a_fake_program_starts_at_once_while_other_threads_start_theirs() {
    let start_many = || {
        for _ in 0..200 {
            let dir = TestDir::new();
            let fake = Fake::new(&dir, &NOTHING, "");
            let mut child = run::command(&fake.exe, dir.path(), "setup")
                .spawn()
                .unwrap_or_else(|error| panic!("the fake program did not start: {error}"));
            drop(child.stdin.take());
            child.wait().unwrap();
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(start_many);
        }
    });
}

#[cfg(unix)]
#[test]
fn the_new_folder_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, _fake, _result) = run_with(&LEAVES_A_FILE, r#"{"ok":true,"thumbprint":"T"}"#);
    let folder = dir.path().join("agents").join("coda");
    let mode = std::fs::metadata(folder).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn a_missing_program_is_said_and_makes_no_folder() {
    let dir = TestDir::new();
    let agents = dir.path().join("agents");
    let missing = dir.path().join("push-agent-bridge-missing");
    let result = set_up(&missing, &agents, &form("coda"), LONG);
    assert_eq!(
        result,
        Err("push-agent-bridge is missing next to the tray.".to_owned())
    );
    assert!(!agents.exists());
}

#[test]
fn a_good_answer_gives_the_folder_and_the_thumbprint() {
    let (dir, _fake, result) = run_with(
        &NOTHING,
        r#"{"ok":true,"user_id":"u-1","thumbprint":"AB:CD"}"#,
    );
    let folder = dir.path().join("agents").join("coda");
    assert_eq!(result, Ok((folder.clone(), "AB:CD".to_owned())));
    assert!(folder.is_dir());
}

#[test]
fn the_code_goes_in_standard_input_and_never_in_the_arguments() {
    let (dir, fake, _result) = run_with(&NOTHING, r#"{"ok":true,"thumbprint":"T"}"#);
    let arguments = fake.read("args.txt");
    assert!(!arguments.contains(CODE), "the code is in an argument");
    assert!(arguments.contains("--dir"));
    assert!(arguments.contains("setup"));
    assert!(arguments.contains("coda"));
    let folder = dir.path().join("agents").join("coda");
    assert!(arguments.contains(&folder.display().to_string()));
    let input: serde_json::Value = serde_json::from_str(fake.read("stdin.txt").trim()).unwrap();
    assert!(input["code"] == CODE, "the code is not in standard input");
    assert_eq!(input["server"], "https://chat.example.com");
    assert_eq!(input["name"], "coda");
    assert_eq!(input["coda"], "coda");
    assert_eq!(input["default_permission_mode"], "plan");
    assert_eq!(input["own_agents_in_bypass"], false);
    assert_eq!(input["work_folder"], std::env::temp_dir().to_str().unwrap());
}

#[test]
fn each_problem_code_has_its_sentence() {
    let table = [
        (
            "code_refused",
            "The code is wrong, used or too old. Make a new agent in the web app and use its code.",
        ),
        (
            "unreachable",
            "The server could not be reached. Check the address and try again.",
        ),
        (
            "bad_server",
            "Use only the address, such as https://chat.example.com.",
        ),
        ("rate_limited", "Too many tries. Wait a few minutes."),
        (
            "bad_name",
            "Use 1 to 32 small letters, digits and dashes. Start with a letter.",
        ),
        (
            "already_set_up",
            "This computer already has an agent with that name. Choose another name.",
        ),
        (
            "busy",
            "Another agent is being connected on this computer. Wait a moment and try again.",
        ),
        ("no_folder", "That folder does not exist."),
        (
            "no_coda",
            "Coda was not found. Give the full path to the program.",
        ),
        (
            "key_failed",
            "This computer could not make a key for the agent.",
        ),
        ("bad_request", GENERIC),
        ("failed", GENERIC),
    ];
    for (code, sentence) in table {
        let (_dir, _fake, result) = run_with(&NOTHING, &failure(code));
        assert_eq!(result, Err(sentence.to_owned()), "code {code}");
    }
}

/// The bridge's test compares its codes with the same list.
#[test]
fn the_tray_knows_every_code_of_the_bridge() {
    let listed: std::collections::BTreeSet<&str> =
        include_str!("../../../push-bridge/src/setup/codes.txt")
            .lines()
            .collect();
    // These two say nothing that a person can act on: the general sentence.
    let mut known = std::collections::BTreeSet::from(["bad_request", "failed"]);
    known.extend(SENTENCES.iter().map(|(code, _)| *code));
    assert_eq!(known, listed);
}

#[test]
fn an_unknown_code_or_an_answer_that_is_no_json_is_the_general_sentence() {
    for answer in [
        failure("something_new"),
        "not json at all".to_owned(),
        r#"{"ok":false}"#.to_owned(),
        r#"{"ok":true}"#.to_owned(),
        r#"{"ok":true,"thumbprint":""}"#.to_owned(),
        "[]".to_owned(),
    ] {
        let (_dir, _fake, result) = run_with(&NOTHING, &answer);
        assert_eq!(result, Err(GENERIC.to_owned()), "answer {answer}");
    }
}

#[test]
fn a_folder_with_files_stays_after_a_failure_so_a_repeat_can_finish() {
    let (dir, _fake, result) = run_with(&LEAVES_A_FILE, &failure("unreachable"));
    assert!(result.is_err());
    let folder = dir.path().join("agents").join("coda");
    assert!(folder.join("config.json").is_file());
}

#[test]
fn an_empty_new_folder_is_removed_after_a_failure() {
    let (dir, _fake, result) = run_with(&NOTHING, &failure("unreachable"));
    assert!(result.is_err());
    assert!(dir.path().join("agents").is_dir());
    assert!(!dir.path().join("agents").join("coda").exists());
}

#[test]
fn an_empty_folder_that_was_there_before_is_left_alone() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NOTHING, &failure("unreachable"));
    let folder = dir.mkdir("agents/coda");
    let result = set_up(&fake.exe, &dir.path().join("agents"), &form("coda"), LONG);
    assert!(result.is_err());
    assert!(folder.is_dir());
}

#[test]
fn a_program_that_never_answers_is_killed_after_the_limit() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NEVER_ENDS, "");
    let agents = dir.path().join("agents");
    let started = Instant::now();
    let result = set_up(
        &fake.exe,
        &agents,
        &form("coda"),
        Duration::from_millis(500),
    );
    assert_eq!(result, Err(GENERIC.to_owned()));
    // The program would run for a minute by itself: only the kill ends it sooner.
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(!agents.join("coda").exists());
}

#[test]
fn an_answer_that_came_is_kept_when_the_program_then_hangs() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NEVER_ENDS, r#"{"ok":true,"thumbprint":"T"}"#);
    let started = Instant::now();
    let result = set_up(&fake.exe, &dir.path().join("agents"), &form("coda"), LONG);
    assert_eq!(result.map(|(_, thumbprint)| thumbprint), Ok("T".to_owned()));
    assert!(started.elapsed() < Duration::from_secs(20), "it was killed");
}

#[test]
fn a_refusal_that_came_is_kept_when_the_program_then_hangs() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NEVER_ENDS, &failure("code_refused"));
    let result = set_up(&fake.exe, &dir.path().join("agents"), &form("coda"), LONG);
    assert_eq!(
        result,
        Err(
            "The code is wrong, used or too old. Make a new agent in the web app and use its code."
                .to_owned()
        )
    );
}

#[test]
fn a_child_that_keeps_standard_output_open_does_not_delay_the_answer() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &LEAVES_A_CHILD, r#"{"ok":true,"thumbprint":"T"}"#);
    let started = Instant::now();
    let result = set_up(&fake.exe, &dir.path().join("agents"), &form("coda"), LONG);
    assert_eq!(result.map(|(_, thumbprint)| thumbprint), Ok("T".to_owned()));
    assert!(started.elapsed() < Duration::from_secs(15));
}

#[test]
fn a_program_that_does_not_read_its_input_does_not_hold_the_tray() {
    let dir = TestDir::new();
    let program = dir.path().join(if cfg!(windows) {
        "bridge.cmd"
    } else {
        "bridge.sh"
    });
    let text = if cfg!(windows) {
        "@echo off\r\necho {\"ok\":true,\"thumbprint\":\"T\"}\r\nping -n 60 127.0.0.1 >nul\r\n"
    } else {
        "#!/bin/sh\necho '{\"ok\":true,\"thumbprint\":\"T\"}'\nexec sleep 60\n"
    };
    write_program(&program, text);
    let mut big = form("coda");
    big.coda = "c".repeat(4 * 1024 * 1024);
    let started = Instant::now();
    let result = set_up(&program, &dir.path().join("agents"), &big, LONG);
    assert_eq!(result.map(|(_, thumbprint)| thumbprint), Ok("T".to_owned()));
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn an_answer_that_is_whole_only_when_the_program_is_killed_is_kept() {
    let dir = TestDir::new();
    // The limit is 5 s, so that a slow computer still starts the program in time; the
    // kill is what ends the wait, the test takes as long as the limit.
    // No line break at the end: the answer is complete only when the pipe closes. The
    // program loops by itself: a child such as `ping` would keep the pipe open.
    let answer = dir.path().join("answer.json");
    std::fs::write(&answer, r#"{"ok":true,"thumbprint":"T"}"#).unwrap();
    let program = dir.path().join(if cfg!(windows) {
        "bridge.cmd"
    } else {
        "bridge.sh"
    });
    let text = if cfg!(windows) {
        format!(
            "@echo off\r\ntype \"{}\"\r\n:again\r\ngoto again\r\n",
            answer.display()
        )
    } else {
        format!("#!/bin/sh\ncat '{}'\nexec sleep 60\n", answer.display())
    };
    write_program(&program, &text);
    let started = Instant::now();
    let result = set_up(
        &program,
        &dir.path().join("agents"),
        &form("coda"),
        Duration::from_secs(5),
    );
    assert_eq!(result.map(|(_, thumbprint)| thumbprint), Ok("T".to_owned()));
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn the_program_gets_its_arguments_and_no_link_variable() {
    let command = run::command(Path::new("bridge"), Path::new("folder"), "setup");
    let arguments: Vec<_> = command.get_args().collect();
    assert_eq!(arguments, ["--dir", "folder", "setup"]);
    let removed = command
        .get_envs()
        .any(|(name, value)| name == push_mcp_connections::LINK_ENV && value.is_none());
    assert!(
        removed,
        "the link variable stays in the program's environment"
    );
}

#[test]
fn much_output_does_not_stop_the_program() {
    let (_dir, _fake, result) = run_with(&MUCH_OUTPUT, r#"{"ok":true,"thumbprint":"T"}"#);
    assert_eq!(result.map(|(_, thumbprint)| thumbprint), Ok("T".to_owned()));
}

#[test]
fn a_program_that_cannot_start_is_the_general_sentence() {
    let dir = TestDir::new();
    let not_a_program = dir.path().join("push-agent-bridge");
    std::fs::write(&not_a_program, "plain text").unwrap();
    let result = set_up(
        &not_a_program,
        &dir.path().join("agents"),
        &form("coda"),
        LONG,
    );
    assert_eq!(result, Err(GENERIC.to_owned()));
    assert!(!dir.path().join("agents").join("coda").exists());
}

#[test]
fn a_folder_that_cannot_be_made_is_the_general_sentence() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NOTHING, &failure("failed"));
    let in_the_way = dir.path().join("agents");
    std::fs::write(&in_the_way, "a file").unwrap();
    let result = set_up(&fake.exe, &in_the_way, &form("coda"), LONG);
    assert_eq!(result, Err(GENERIC.to_owned()));
}

#[test]
fn only_the_first_line_of_the_output_is_the_answer() {
    let mut source = std::io::Cursor::new(b"first\nsecond\n".to_vec());
    assert_eq!(run::read_head(&mut source), b"first\n");
    let mut long = std::io::Cursor::new(vec![b'x'; 100_000]);
    assert_eq!(run::read_head(&mut long).len(), 4096);
}
