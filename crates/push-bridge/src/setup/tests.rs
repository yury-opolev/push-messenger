use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tracing_subscriber::EnvFilter;

use super::*;
use crate::config::{BackendKind, KeyStorage};
use crate::logging;
use crate::test_dir::TestDir;

const CODE: &str = "SECRET-CODE-0123456789";
const KEY_NAME: &str = "push-messenger-agent-coda";
const USER: &str = "user-1";

fn done() -> SetupDone {
    SetupDone {
        user_id: USER.to_owned(),
        thumbprint: "thumbprint-1".to_owned(),
    }
}

/// A key and a server that answer as told, and remember what they were asked.
struct Fake {
    has_key: Result<bool, SetupProblem>,
    enroll: Result<SetupDone, SetupProblem>,
    sign_in: Result<SetupDone, SetupProblem>,
    calls: Mutex<Vec<String>>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            has_key: Ok(false),
            enroll: Ok(done()),
            sign_in: Ok(done()),
            calls: Mutex::default(),
        }
    }
}

impl Fake {
    fn enrolling(enroll: Result<SetupDone, SetupProblem>) -> Self {
        Self {
            enroll,
            ..Self::default()
        }
    }

    fn called(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Enroller for Fake {
    async fn has_key(&self, _config: &Config, _dir: &Path) -> Result<bool, SetupProblem> {
        self.has_key
    }

    async fn enroll(
        &self,
        config: &Config,
        dir: &Path,
        code: &str,
    ) -> Result<SetupDone, SetupProblem> {
        assert!(dir.join(CONFIG_FILE).is_file(), "written before the key");
        self.called(format!("enroll {} {code}", config.key.name));
        self.enroll.clone()
    }

    async fn sign_in(&self, config: &Config, _dir: &Path) -> Result<SetupDone, SetupProblem> {
        self.called(format!("sign_in {}", config.key.name));
        self.sign_in.clone()
    }
}

/// The agent's folder (not there yet), a work folder and a program.
struct Fixture {
    root: TestDir,
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TestDir::new();
        root.mkdir("work");
        std::fs::write(root.path().join("coda.exe"), "a program").unwrap();
        let dir = root.path().join("agents").join("coda");
        Self { root, dir }
    }

    /// The agent's folder with `files` in it.
    fn with_files(files: &[(&str, &str)]) -> Self {
        let fixture = Self::new();
        std::fs::create_dir_all(&fixture.dir).unwrap();
        for (name, content) in files {
            std::fs::write(fixture.dir.join(name), content).unwrap();
        }
        fixture
    }

    fn work(&self) -> PathBuf {
        self.root.path().join("work")
    }

    fn coda(&self) -> PathBuf {
        self.root.path().join("coda.exe")
    }

    fn request(&self) -> Value {
        json!({
            "server": "https://chat.example.com",
            "code": CODE,
            "name": "coda",
            "work_folder": self.work(),
            "coda": self.coda(),
        })
    }

    /// A good request with one field changed.
    fn with(&self, field: &str, value: impl Into<Value>) -> Value {
        let mut request = self.request();
        request[field] = value.into();
        request
    }

    async fn run(&self, request: &Value, enroller: &Fake) -> Result<SetupDone, SetupProblem> {
        run(&self.dir, &mut request.to_string().as_bytes(), enroller).await
    }

    fn config(&self) -> Config {
        Config::load(&self.dir.join(CONFIG_FILE)).unwrap()
    }

    fn enrolled_user(&self) -> Option<String> {
        StateFile::load(&self.dir.join(STATE_FILE))
            .unwrap()
            .get()
            .enrolled_user_id
    }

    /// Every file of the agent's folder with its bytes; empty when there is no folder.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return BTreeMap::new();
        };
        entries
            .map(|entry| entry.unwrap().path())
            .map(|path| (path.clone(), std::fs::read(&path).unwrap()))
            .collect()
    }
}

#[tokio::test]
async fn a_good_request_writes_a_configuration_and_stores_the_agent() {
    let fixture = Fixture::new();
    let fake = Fake::default();
    assert_eq!(fixture.run(&fixture.request(), &fake).await, Ok(done()));

    let config = fixture.config();
    config.validate().unwrap();
    assert_eq!(config.api_url, "https://chat.example.com");
    assert!(!config.allow_insecure_transport);
    assert_eq!(config.roots, [fixture.work()]);
    assert_eq!(config.default_folder, fixture.work());
    assert_eq!(config.backend, BackendKind::Coda);
    assert_eq!(config.coda.unwrap().exe, fixture.coda());
    assert_eq!(config.key.name, KEY_NAME);
    let storage = if cfg!(windows) {
        KeyStorage::Windows
    } else {
        KeyStorage::SoftwareFile
    };
    assert_eq!(config.key.storage, storage);
    assert_eq!(fake.calls(), [format!("enroll {KEY_NAME} {CODE}")]);
    assert_eq!(fixture.enrolled_user().as_deref(), Some(USER));
    let names: Vec<_> = fixture.files().into_keys().collect();
    assert_eq!(
        names,
        [fixture.dir.join(CONFIG_FILE), fixture.dir.join(STATE_FILE)]
    );
}

#[tokio::test]
async fn a_byte_order_mark_and_blanks_around_the_code_do_no_harm() {
    let fixture = Fixture::new();
    let fake = Fake::default();
    let request = fixture.with("code", format!(" {CODE}\r\n"));
    let input = format!("\u{feff}{request}\r\n");
    let result = run(&fixture.dir, &mut input.as_bytes(), &fake).await;
    assert_eq!(result, Ok(done()));
    assert_eq!(fake.calls(), [format!("enroll {KEY_NAME} {CODE}")]);
}

#[tokio::test]
async fn an_address_is_https_or_this_computer_and_nothing_more() {
    for (server, stored) in [
        ("https://chat.example.com", "https://chat.example.com"),
        ("https://chat.example.com/", "https://chat.example.com"),
        (
            "https://chat.example.com:8443",
            "https://chat.example.com:8443",
        ),
        ("http://localhost:8080", "http://localhost:8080"),
        ("http://127.0.0.1:8080/", "http://127.0.0.1:8080"),
        ("http://[::1]:8080", "http://[::1]:8080"),
    ] {
        let fixture = Fixture::new();
        let request = fixture.with("server", server);
        let result = fixture.run(&request, &Fake::default()).await;
        assert_eq!(result, Ok(done()), "{server}");
        assert_eq!(fixture.config().api_url, stored);
    }
}

#[tokio::test]
async fn any_other_address_is_a_bad_server() {
    for server in [
        "",
        "chat.example.com",
        "http://example.com",
        "http://localhost.example.com",
        "http://192.168.1.5",
        "ftp://example.com",
        "https://",
        "https://example.com/chat",
        "https://example.com//",
        "https://user@example.com",
        "https://user:word@example.com",
        "https://:word@example.com",
        "https://example.com?x=1",
        "https://example.com/#part",
    ] {
        let fixture = Fixture::new();
        let request = fixture.with("server", server);
        refuses(&fixture, &request, SetupProblem::BadServer).await;
    }
}

/// `request` is refused, and nothing is written, asked or enrolled.
async fn refuses(fixture: &Fixture, request: &Value, problem: SetupProblem) {
    let fake = Fake::default();
    let result = fixture.run(request, &fake).await;
    assert_eq!(result, Err(problem));
    assert_eq!(fake.calls(), Vec::<String>::new());
    assert!(!fixture.dir.exists());
}

#[tokio::test]
async fn a_name_has_1_to_32_small_letters_digits_and_dashes() {
    let too_long = "a".repeat(33);
    for name in [
        "", "Coda", "../x", "a/b", "1a", "-a", "a_b", "a b", "é", &too_long,
    ] {
        let fixture = Fixture::new();
        refuses(&fixture, &fixture.with("name", name), SetupProblem::BadName).await;
    }
    let longest = "a".repeat(32);
    for name in ["a", "coda-2", &longest] {
        let fixture = Fixture::new();
        let result = fixture
            .run(&fixture.with("name", name), &Fake::default())
            .await;
        assert_eq!(result, Ok(done()), "{name}");
        assert_eq!(
            fixture.config().key.name,
            format!("push-messenger-agent-{name}")
        );
    }
}

#[tokio::test]
async fn the_work_folder_must_be_a_folder_with_its_full_path() {
    let fixture = Fixture::new();
    let missing = fixture.root.path().join("missing");
    for folder in [missing, fixture.coda(), PathBuf::new(), PathBuf::from(".")] {
        let request = fixture.with("work_folder", folder.to_str().unwrap());
        refuses(&fixture, &request, SetupProblem::NoFolder).await;
    }
}

#[tokio::test]
async fn the_program_must_be_there_and_must_open() {
    let fixture = Fixture::new();
    let empty = fixture.root.path().join("empty.exe");
    std::fs::write(&empty, "").unwrap();
    for program in [
        fixture.root.path().join("missing.exe"),
        PathBuf::from("push-bridge-test-no-such-program"),
        PathBuf::new(),
        fixture.work(),
        empty,
    ] {
        let request = fixture.with("coda", program.to_str().unwrap());
        refuses(&fixture, &request, SetupProblem::NoCoda).await;
    }
}

#[tokio::test]
async fn a_program_from_the_path_is_stored_with_its_full_path() {
    let name = if cfg!(windows) { "cmd" } else { "sh" };
    let fixture = Fixture::new();
    let result = fixture
        .run(&fixture.with("coda", name), &Fake::default())
        .await;
    assert_eq!(result, Ok(done()));
    let stored = fixture.config().coda.unwrap().exe;
    assert!(stored.is_absolute(), "{}", stored.display());
    assert_eq!(Some(stored), crate::exe::resolve(Path::new(name)));
}

/// The folder is refused, every file in it stays, and nothing is enrolled.
async fn leaves_alone(files: &[(&str, &str)], has_key: bool) {
    let fixture = Fixture::with_files(files);
    let before = fixture.files();
    let fake = Fake {
        has_key: Ok(has_key),
        ..Fake::default()
    };
    let result = fixture.run(&fixture.request(), &fake).await;
    assert_eq!(result, Err(SetupProblem::AlreadySetUp), "{files:?}");
    assert_eq!(fixture.files(), before);
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_folder_that_setup_did_not_make_is_left_alone() {
    let other_key = r#"{"api_url":"https://a.example.com","backend":"echo","key":{"name":"mine"}}"#;
    leaves_alone(&[("state.json", r#"{"enrolled_user_id":"user-9"}"#)], false).await;
    leaves_alone(&[("state.json", "broken")], false).await;
    leaves_alone(&[("state.json", "{}")], false).await;
    leaves_alone(&[("config.json", other_key)], false).await;
    leaves_alone(&[("config.json", "no json")], false).await;
    leaves_alone(&[("agent-key.p8", "a key")], false).await;
    leaves_alone(&[], true).await;
}

#[tokio::test]
async fn an_agent_that_works_is_not_set_up_again() {
    let fixture = Fixture::new();
    let request = fixture.request();
    fixture.run(&request, &Fake::default()).await.unwrap();
    let before = fixture.files();
    let fake = Fake::default();
    let result = fixture.run(&request, &fake).await;
    assert_eq!(result, Err(SetupProblem::AlreadySetUp));
    assert_eq!(fixture.files(), before);
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn after_a_refused_code_a_new_one_works_with_the_same_key() {
    let fixture = Fixture::new();
    let refused = Fake::enrolling(Err(SetupProblem::CodeRefused));
    let result = fixture.run(&fixture.request(), &refused).await;
    assert_eq!(result, Err(SetupProblem::CodeRefused));
    assert!(!fixture.dir.join(STATE_FILE).exists());

    let second = Fake {
        has_key: Ok(true),
        ..Fake::default()
    };
    let result = fixture.run(&fixture.with("code", "NEW"), &second).await;
    assert_eq!(result, Ok(done()));
    assert_eq!(second.calls(), [format!("enroll {KEY_NAME} NEW")]);
    assert_eq!(fixture.enrolled_user().as_deref(), Some(USER));
}

#[tokio::test]
async fn a_lost_answer_is_made_good_with_the_key_alone() {
    let fixture = Fixture::new();
    let lost = Fake::enrolling(Err(SetupProblem::Unreachable));
    let result = fixture.run(&fixture.request(), &lost).await;
    assert_eq!(result, Err(SetupProblem::Unreachable));

    finishes_with_the_key(&fixture).await;
}

#[tokio::test]
async fn a_stop_before_the_id_is_stored_is_made_good_the_same_way() {
    let fixture = Fixture::new();
    fixture
        .run(&fixture.request(), &Fake::default())
        .await
        .unwrap();
    // As the SDK leaves it: the device is stored, the agent's id is not.
    let device = r#"{"device_id":"5f0c1d3e-0000-4000-8000-000000000000"}"#;
    std::fs::write(fixture.dir.join(STATE_FILE), device).unwrap();

    finishes_with_the_key(&fixture).await;
}

/// The next run finds the key in use, signs in with it and stores the id.
async fn finishes_with_the_key(fixture: &Fixture) {
    let known = Fake {
        has_key: Ok(true),
        enroll: Err(SetupProblem::KeyInUse),
        ..Fake::default()
    };
    let result = fixture.run(&fixture.with("code", "NEW"), &known).await;
    assert_eq!(result, Ok(done()));
    assert_eq!(
        known.calls(),
        [
            format!("enroll {KEY_NAME} NEW"),
            format!("sign_in {KEY_NAME}")
        ]
    );
    assert_eq!(fixture.enrolled_user().as_deref(), Some(USER));
}

#[tokio::test]
async fn a_key_in_use_in_a_new_folder_does_not_sign_in() {
    let fixture = Fixture::new();
    let fake = Fake::enrolling(Err(SetupProblem::KeyInUse));
    let result = fixture.run(&fixture.request(), &fake).await;
    assert_eq!(result, Err(SetupProblem::KeyInUse));
    assert_eq!(answer(&result), r#"{"code":"already_set_up","ok":false}"#);
    assert_eq!(fake.calls(), [format!("enroll {KEY_NAME} {CODE}")]);
    // Nothing is left that a next run could take for its own.
    assert_eq!(fixture.files(), BTreeMap::new());
}

#[tokio::test]
async fn input_that_is_no_request_is_a_bad_request() {
    let fixture = Fixture::new();
    let mut without_name = fixture.request();
    without_name.as_object_mut().unwrap().remove("name");
    let padding = " ".repeat(16 * 1024);
    for input in [
        String::new(),
        "{".to_owned(),
        "[]".to_owned(),
        fixture.with("extra", 1).to_string(),
        fixture.with("code", " ").to_string(),
        fixture.with("code", "x".repeat(257)).to_string(),
        without_name.to_string(),
        format!("{}{padding}", fixture.request()),
    ] {
        let fake = Fake::default();
        let result = run(&fixture.dir, &mut input.as_bytes(), &fake).await;
        assert_eq!(result, Err(SetupProblem::BadRequest));
        assert!(!fixture.dir.exists());
    }
    let not_text = run(&fixture.dir, &mut &b"\xff\xfe"[..], &Fake::default()).await;
    assert_eq!(not_text, Err(SetupProblem::BadRequest));
}

#[tokio::test]
async fn a_folder_that_cannot_be_written_is_a_failure() {
    let fixture = Fixture::new();
    // A file where the folder of all agents should be.
    std::fs::write(fixture.root.path().join("agents"), "x").unwrap();
    let fake = Fake::default();
    let result = fixture.run(&fixture.request(), &fake).await;
    assert_eq!(result, Err(SetupProblem::Failed));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn the_answer_is_one_line_of_json() {
    let line = answer(&Ok(done()));
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"ok": true, "user_id": USER, "thumbprint": "thumbprint-1"})
    );
    for (problem, code) in [
        (SetupProblem::BadRequest, "bad_request"),
        (SetupProblem::BadServer, "bad_server"),
        (SetupProblem::BadName, "bad_name"),
        (SetupProblem::AlreadySetUp, "already_set_up"),
        (SetupProblem::NoFolder, "no_folder"),
        (SetupProblem::NoCoda, "no_coda"),
        (SetupProblem::KeyFailed, "key_failed"),
        (SetupProblem::CodeRefused, "code_refused"),
        (SetupProblem::KeyInUse, "already_set_up"),
        (SetupProblem::Unreachable, "unreachable"),
        (SetupProblem::Failed, "failed"),
    ] {
        let line = answer(&Err(problem));
        assert!(!line.contains('\n'));
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"ok": false, "code": code})
        );
    }
}

/// Where the log goes in a test.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn no_answer_log_line_or_file_holds_the_code() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = logging::subscriber(move || writer.clone(), EnvFilter::new("trace"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(event = "the log works");
        runtime.block_on(every_outcome());
    });
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("the log works"));
    assert!(!log.contains(CODE));
}

/// Runs into every problem and once to the end, and looks for the code each time.
async fn every_outcome() {
    let fixture = Fixture::new();
    for request in [
        fixture.with("extra", 1),
        fixture.with("server", CODE),
        fixture.with("name", CODE),
        fixture.with("work_folder", CODE),
        fixture.with("coda", CODE),
    ] {
        holds_no_code(&fixture, &request, &Fake::default()).await;
    }
    let taken = Fake {
        has_key: Ok(true),
        ..Fake::default()
    };
    holds_no_code(&fixture, &fixture.request(), &taken).await;
    for enroll in [
        Err(SetupProblem::KeyFailed),
        Err(SetupProblem::CodeRefused),
        Err(SetupProblem::KeyInUse),
        Err(SetupProblem::Unreachable),
        Err(SetupProblem::Failed),
        Ok(done()),
    ] {
        let fixture = Fixture::new();
        holds_no_code(&fixture, &fixture.request(), &Fake::enrolling(enroll)).await;
    }
}

async fn holds_no_code(fixture: &Fixture, request: &Value, enroller: &Fake) {
    let result = fixture.run(request, enroller).await;
    assert!(!answer(&result).contains(CODE));
    for content in fixture.files().into_values() {
        assert!(!String::from_utf8(content).unwrap().contains(CODE));
    }
}
