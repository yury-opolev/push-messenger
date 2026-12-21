use super::*;
use crate::test_dir::TestDir;
use std::time::Instant;

const CODE: &str = "ONE-TIME-CODE-123";
const GENERIC: &str = "The agent could not be connected. Try again.";
const LONG: Duration = Duration::from_secs(30);

/// A program that records its arguments and what it reads, runs `extra`, and prints
/// `answer`.
struct Fake {
    exe: PathBuf,
    record: PathBuf,
}

impl Fake {
    fn new(dir: &TestDir, extra: &Extra, answer: &str) -> Self {
        let record = dir.mkdir("record");
        let exe = write_script(dir.path(), &record, extra, answer);
        Self { exe, record }
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.record.join(file)).unwrap_or_default()
    }
}

/// What a fake program does besides recording, for each kind of system.
struct Extra {
    unix: &'static str,
    windows: &'static str,
}

const NOTHING: Extra = Extra {
    unix: "",
    windows: "",
};

/// Leaves a file in the folder it was given.
const LEAVES_A_FILE: Extra = Extra {
    unix: "echo x > \"$2/config.json\"",
    windows: "echo x > \"%~2\\config.json\"",
};

/// Never ends by itself.
const NEVER_ENDS: Extra = Extra {
    unix: "exec sleep 60",
    windows: "ping -n 10 127.0.0.1 >nul",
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
        let text = format!(
            "@echo off\r\necho %* > \"{record}\\args.txt\"\r\nfindstr \"^\" > \"{record}\\stdin.txt\"\r\necho {answer}\r\n{}\r\n",
            extra.windows
        );
        std::fs::write(&path, text).unwrap();
        path
    } else {
        let path = dir.join("bridge.sh");
        let text = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{record}/args.txt'\ncat > '{record}/stdin.txt'\nprintf '%s\\n' '{answer}'\n{}\n",
            extra.unix
        );
        std::fs::write(&path, text).unwrap();
        make_executable(&path);
        path
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

fn form(name: &str) -> SetupForm {
    SetupForm {
        code: CODE.to_owned(),
        server: "https://chat.example.com".to_owned(),
        name: name.to_owned(),
        work_folder: std::env::temp_dir(),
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
    assert!(!arguments.contains(CODE), "arguments: {arguments}");
    assert!(arguments.contains("--dir"));
    assert!(arguments.contains("setup"));
    assert!(arguments.contains("coda"));
    let folder = dir.path().join("agents").join("coda");
    assert!(arguments.contains(&folder.display().to_string()));
    let input: serde_json::Value = serde_json::from_str(fake.read("stdin.txt").trim()).unwrap();
    assert_eq!(input["code"], CODE);
    assert_eq!(input["server"], "https://chat.example.com");
    assert_eq!(input["name"], "coda");
    assert_eq!(input["coda"], "coda");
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
        ("bad_server", "The address must start with https://."),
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
fn a_program_that_never_ends_is_killed_after_the_limit() {
    let dir = TestDir::new();
    let fake = Fake::new(&dir, &NEVER_ENDS, r#"{"ok":true,"thumbprint":"T"}"#);
    let agents = dir.path().join("agents");
    let started = Instant::now();
    let result = set_up(
        &fake.exe,
        &agents,
        &form("coda"),
        Duration::from_millis(500),
    );
    assert_eq!(result, Err(GENERIC.to_owned()));
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(!agents.join("coda").exists());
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
fn the_output_is_read_to_its_end_and_only_its_head_is_kept() {
    let mut source = std::io::Cursor::new(vec![b'x'; 100_000]);
    let head = run::read_head(&mut source);
    assert_eq!(head.len(), 4096);
    assert_eq!(source.position(), 100_000, "the rest was read too");
}
