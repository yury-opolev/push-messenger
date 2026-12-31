use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::test_dir::TestDir;

/// An auth-svc of three routes. It notes each request that it got: the path and the body.
struct Server {
    url: String,
    got: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Server {
    /// `answers` by path: the status and the body.
    async fn start(answers: &[(&'static str, u16, Value)]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let got = Arc::new(Mutex::new(Vec::new()));
        let answers: HashMap<_, _> = answers
            .iter()
            .map(|(path, status, body)| ((*path).to_owned(), (*status, body.to_string())))
            .collect();
        let notes = Arc::clone(&got);
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                serve(stream, &answers, &notes).await;
            }
        });
        Self { url, got }
    }

    fn take(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.got.lock().unwrap())
    }
}

async fn serve(
    mut stream: TcpStream,
    answers: &HashMap<String, (u16, String)>,
    notes: &Mutex<Vec<(String, Value)>>,
) {
    let mut read = Vec::new();
    let mut part = [0u8; 4096];
    let (path, body) = loop {
        let count = stream.read(&mut part).await.unwrap();
        read.extend_from_slice(&part[..count]);
        let text = String::from_utf8_lossy(&read).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head.to_lowercase();
        let length = length.split("content-length: ").nth(1).unwrap_or("0");
        let length: usize = length.lines().next().unwrap().trim().parse().unwrap();
        if body.len() >= length {
            let path = head.split(' ').nth(1).unwrap().to_owned();
            break (path, serde_json::from_str(body).unwrap_or(Value::Null));
        }
    };
    let (status, answer) = answers[&path].clone();
    notes.lock().unwrap().push((path, body));
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        answer.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(answer.as_bytes()).await.unwrap();
    let _ = stream.shutdown().await;
}

const ID: &str = "01941f29-7c00-7000-8000-000000000001";
const CONFIG: &str = "/v1/computers/config";
const CONNECT: &str = "/v1/computers";
const LEAVE: &str = "/v1/computers/disconnect";

fn settings(web_url: Value) -> (&'static str, u16, Value) {
    (
        CONFIG,
        200,
        json!({ "audience": "push", "web_url": web_url }),
    )
}

fn good_answers() -> [(&'static str, u16, Value); 3] {
    [
        settings(json!("https://chat.example.com")),
        (CONNECT, 201, json!({ "computer_id": ID })),
        (LEAVE, 204, Value::Null),
    ]
}

fn refusal(code: &str) -> Value {
    json!({ "error": { "code": code, "message": "no", "retryable": false } })
}

fn computer(server: &Server, dir: &TestDir) -> Computer {
    Computer::new(&server.url, dir.path(), KeyStorage::SoftwareFile).unwrap()
}

/// Sends `GET target` to the port, as a browser does; the status of the answer.
async fn visit(port: u16, host: &str, target: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(!answer.contains("the-code"), "the page repeats the code");
    answer.split(' ').nth(1).unwrap().to_owned()
}

/// A person who agrees at once. It keeps the page that was opened, and what came back first
/// for the bad visits.
#[derive(Clone, Default)]
struct Person {
    page: Arc<Mutex<Option<url::Url>>>,
    refused: Arc<Mutex<Vec<String>>>,
}

impl Person {
    fn field(&self, wanted: &str) -> String {
        let page = self.page.lock().unwrap().clone().unwrap();
        let fragment = page.fragment().unwrap().to_owned();
        let mut fields = url::form_urlencoded::parse(fragment.as_bytes());
        fields
            .find(|(name, _)| name == wanted)
            .unwrap()
            .1
            .into_owned()
    }
}

impl Browser for Person {
    fn open(&self, page: &str) {
        *self.page.lock().unwrap() = Some(page.parse().unwrap());
        let person = self.clone();
        tokio::spawn(async move {
            let port: u16 = person.field("port").parse().unwrap();
            let state = person.field("state");
            let host = format!("127.0.0.1:{port}");
            let good = format!("/callback?code=the-code&state={state}");
            for (host, target) in [
                (host.as_str(), "/callback?code=evil&state=wrong"),
                (host.as_str(), "/callback?code=evil"),
                ("evil.example.com", good.as_str()),
                (host.as_str(), "/"),
            ] {
                let status = visit(port, host, target).await;
                person.refused.lock().unwrap().push(status);
            }
            assert_eq!(visit(port, &host, &good).await, "200");
        });
    }
}

#[tokio::test]
async fn the_browser_brings_the_code_and_only_with_the_right_state() {
    let (server, dir) = (Server::start(&good_answers()).await, TestDir::new());
    let computer = computer(&server, &dir);
    let person = Person::default();
    let done = computer.connect(" My desk ", &person).await.unwrap();
    assert_eq!(done["computer_id"], ID);
    assert_eq!(done["name"], "My desk");
    assert_eq!(
        *person.refused.lock().unwrap(),
        ["400", "400", "404", "404"]
    );

    let page = person.page.lock().unwrap().clone().unwrap();
    assert!(
        page.as_str()
            .starts_with("https://chat.example.com/connect#")
    );
    assert!(page.as_str().contains("name=My%20desk"));
    assert_eq!(person.field("key_thumbprint"), done["thumbprint"]);
    let got = server.take();
    let (path, body) = &got[1];
    assert_eq!(
        (path.as_str(), &body["code"]),
        (CONNECT, &json!("the-code"))
    );
    let verifier = body["verifier"].as_str().unwrap();
    assert_eq!(person.field("challenge"), challenge(verifier));
    assert!(!page.as_str().contains(verifier));
    // The port is closed.
    let port: u16 = person.field("port").parse().unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn a_typed_code_connects_and_the_status_follows() {
    let (server, dir) = (Server::start(&good_answers()).await, TestDir::new());
    let computer = computer(&server, &dir);
    assert_eq!(computer.status().unwrap()["connected"], false);
    let done = computer.connect_with_code("Desk", "typed").await.unwrap();
    assert_eq!(server.take()[1].1["enrollment_code"], "typed");
    assert_eq!(computer.status().unwrap(), done);
    assert_eq!(computer.record().unwrap().audience, "push");

    let gone = computer.disconnect(false).await.unwrap();
    assert_eq!(gone["connected"], false);
    assert_eq!(computer.status().unwrap(), gone);
    assert_eq!(server.take()[0].0, LEAVE);
    // The key stays, so the same computer comes back.
    let again = computer.connect_with_code("Desk", "typed").await.unwrap();
    assert_eq!(again["thumbprint"], done["thumbprint"]);
}

const STATUS: &str = "/v1/computers/status";

/// A computer whose typed code was taken, and which gets this answer about the approval.
async fn approval_answered(status: u16, answer: Value) -> (Server, Result<Value, Problem>) {
    let answers = [
        settings(Value::Null),
        (CONNECT, 403, refusal("approval_needed")),
        (STATUS, status, answer),
    ];
    let (server, dir) = (Server::start(&answers).await, TestDir::new());
    let mut computer = computer(&server, &dir);
    computer.approval = (Duration::from_millis(400), Duration::from_millis(5));
    let done = computer.connect_with_code("Desk", "typed").await;
    assert_eq!(computer.record().is_some(), done.is_ok());
    (server, done)
}

#[tokio::test]
async fn after_a_typed_code_it_waits_for_the_approval() {
    let approved = json!({ "state": "connected", "computer_id": ID });
    let (server, done) = approval_answered(200, approved).await;
    let done = done.unwrap();
    assert_eq!(
        (&done["computer_id"], &done["name"]),
        (&json!(ID), &json!("Desk"))
    );
    let paths: Vec<_> = server.take().into_iter().map(|(path, _)| path).collect();
    assert_eq!(paths, [CONFIG, CONNECT, STATUS]);

    let (server, waited) = approval_answered(200, json!({ "state": "waiting" })).await;
    assert_eq!(waited, Err(Problem::TimedOut));
    assert!(server.take().len() > 3, "it asks more than once");
    let (_, declined) = approval_answered(200, json!({ "state": "over" })).await;
    assert_eq!(declined, Err(Problem::NotApproved));
}

#[tokio::test]
async fn a_server_that_is_away_for_a_moment_does_not_end_the_wait() {
    let (server, waited) = approval_answered(503, refusal("unavailable")).await;
    assert_eq!(waited, Err(Problem::TimedOut));
    assert!(server.take().len() > 3);
    let (server, refused) = approval_answered(401, refusal("token_invalid")).await;
    assert_eq!(refused, Err(Problem::Failed));
    assert_eq!(server.take().len(), 3);
}

#[tokio::test]
async fn a_server_without_typed_codes_never_gets_one() {
    let mut answers = good_answers();
    answers[0].2["typed_codes"] = json!(false);
    let (server, dir) = (Server::start(&answers).await, TestDir::new());
    let computer = computer(&server, &dir);
    let refused = computer.connect_with_code("Desk", "typed").await;
    assert_eq!(refused, Err(Problem::NoTypedCodes));
    assert_eq!(
        crate::computer::answer(&refused),
        r#"{"code":"no_typed_codes","ok":false}"#
    );
    assert_eq!(server.take().len(), 1, "only the settings were asked for");
}

#[tokio::test]
async fn a_computer_that_the_server_forgot_is_disconnected_here_too() {
    let mut answers = good_answers();
    answers[2] = (LEAVE, 403, refusal("computer_expired"));
    let (server, dir) = (Server::start(&answers).await, TestDir::new());
    let forgotten = computer(&server, &dir);
    forgotten.connect_with_code("Desk", "typed").await.unwrap();
    assert_eq!(
        forgotten.disconnect(false).await.unwrap()["connected"],
        false
    );

    answers[2] = (LEAVE, 503, refusal("unavailable"));
    let (server, dir) = (Server::start(&answers).await, TestDir::new());
    let kept = computer(&server, &dir);
    kept.connect_with_code("Desk", "typed").await.unwrap();
    assert_eq!(kept.disconnect(false).await, Err(Problem::Unreachable));
    assert_eq!(kept.status().unwrap()["connected"], true);
}

#[tokio::test]
async fn each_refusal_has_a_stable_code() {
    for (status, code, expected) in [
        (400, "enrollment_invalid", "code_refused"),
        (409, "identity_in_use", "key_in_use"),
        (409, "too_many_computers", "too_many_computers"),
        (429, "rate_limited", "rate_limited"),
        (503, "unavailable", "unreachable"),
        (400, "something_new", "failed"),
    ] {
        let mut answers = good_answers();
        answers[1] = (CONNECT, status, refusal(code));
        let (server, dir) = (Server::start(&answers).await, TestDir::new());
        let refused = computer(&server, &dir).connect_with_code("Desk", "c").await;
        let line = json!({ "ok": false, "code": expected }).to_string();
        assert_eq!(answer(&refused), line);
        assert_eq!(computer(&server, &dir).record(), None);
    }
}

#[tokio::test]
async fn a_server_without_computers_or_with_a_bad_web_app_opens_no_browser() {
    let off = [(CONFIG, 404, refusal("not_found"))];
    for (answers, expected) in [
        (off, Problem::NotOffered),
        ([settings(Value::Null)], Problem::NoWebApp),
        (
            [settings(json!("file:///c:/windows/system32/calc.exe"))],
            Problem::NoWebApp,
        ),
        (
            [settings(json!("http://chat.example.com"))],
            Problem::NoWebApp,
        ),
    ] {
        let (server, dir) = (Server::start(&answers).await, TestDir::new());
        let person = Person::default();
        let refused = computer(&server, &dir).connect("Desk", &person).await;
        assert_eq!(refused, Err(expected));
        assert!(person.page.lock().unwrap().is_none());
    }
}

/// Nobody agrees.
struct Nobody;

impl Browser for Nobody {
    fn open(&self, _page: &str) {}
}

#[tokio::test]
async fn it_does_not_wait_for_ever() {
    let (server, dir) = (Server::start(&good_answers()).await, TestDir::new());
    let mut computer = computer(&server, &dir);
    computer.patience = Duration::from_millis(50);
    let refused = computer.connect("Desk", &Nobody).await;
    assert_eq!(refused, Err(Problem::TimedOut));
}

#[test]
fn a_bad_server_or_name_is_refused_and_each_server_has_its_own_key() {
    let dir = TestDir::new();
    let made = |server| Computer::new(server, dir.path(), KeyStorage::SoftwareFile);
    assert_eq!(
        made("http://chat.example.com").err(),
        Some(Problem::BadServer)
    );
    let (one, other) = (
        made("https://a.example.com/"),
        made("https://b.example.com"),
    );
    let (one, other) = (one.unwrap(), other.unwrap());
    assert_ne!(one.key.name, other.key.name);
    assert_eq!(
        one.key.name,
        made("https://a.example.com").unwrap().key.name
    );
    for bad in ["", "  ", "a\nb", &"n".repeat(65)] {
        assert_eq!(checked_name(bad), Err(Problem::BadName));
    }
}

#[tokio::test]
async fn the_key_is_deleted_only_when_asked_and_a_missing_one_is_no_obstacle() {
    let (server, dir) = (Server::start(&good_answers()).await, TestDir::new());
    let desk = computer(&server, &dir);
    let first = desk.connect_with_code("Desk", "typed").await.unwrap();
    assert_eq!(desk.disconnect(true).await.unwrap()["connected"], false);
    assert!(!desk.dir.exists());
    let second = desk.connect_with_code("Desk", "typed").await.unwrap();
    assert_ne!(first["thumbprint"], second["thumbprint"]);

    std::fs::remove_file(desk.dir.join(crate::signer::SOFTWARE_KEY_FILE)).unwrap();
    server.take();
    assert_eq!(desk.disconnect(false).await.unwrap()["connected"], false);
    assert_eq!(desk.status().unwrap()["connected"], false);
    assert!(server.take().is_empty());

    // The answer to `connect` got lost: the server still hears of the end.
    desk.connect_with_code("Desk", "typed").await.unwrap();
    std::fs::remove_file(desk.dir.join(RECORD_FILE)).unwrap();
    server.take();
    desk.disconnect(true).await.unwrap();
    let got = server.take();
    let paths: Vec<_> = got.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, [CONFIG, LEAVE]);
}

/// The server did not hear of it, so the key is still needed.
#[tokio::test]
async fn the_key_stays_while_the_server_is_away() {
    let mut answers = good_answers();
    answers[2] = (LEAVE, 503, refusal("unavailable"));
    let (server, dir) = (Server::start(&answers).await, TestDir::new());
    let desk = computer(&server, &dir);
    desk.connect_with_code("Desk", "typed").await.unwrap();
    assert_eq!(desk.disconnect(true).await, Err(Problem::Unreachable));
    assert_eq!(desk.status().unwrap()["connected"], true);
}
