//! Runs the bridge's `setup` with a time limit, and reads what it prints.

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// The most of the answer that is kept. The rest is read and thrown away.
const MAX_ANSWER_BYTES: u64 = 4096;

/// How often the program is looked at while it runs.
const POLL: Duration = Duration::from_millis(10);

/// Runs `<exe> --dir <folder> setup`, gives it `input` and closes its standard input, and
/// returns the first 4 KiB of its standard output. `None` when it could not start, did not
/// end within `limit` (it is killed and reaped then), or could not be waited for.
///
/// The output is read while the program runs, so that a full pipe cannot stop it.
pub(super) fn run(exe: &Path, folder: &Path, input: Vec<u8>, limit: Duration) -> Option<Vec<u8>> {
    let mut child = command(exe, folder).spawn().ok()?;
    send(child.stdin.take().expect("standard input is piped"), input);
    let answer = receive(child.stdout.take().expect("standard output is piped"));
    let deadline = Instant::now() + limit;
    let bytes = answer.recv_timeout(limit).ok();
    if bytes.is_some() && has_ended_by(&mut child, deadline) {
        return bytes;
    }
    child.kill().ok();
    child.wait().ok();
    None
}

fn command(exe: &Path, folder: &Path) -> Command {
    let mut command = crate::hidden_command(exe);
    command
        .arg("--dir")
        .arg(folder)
        .arg("setup")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove(push_mcp_connections::LINK_ENV);
    command
}

/// Writes the input and closes the pipe, in a thread: a program that does not read must
/// not hold the tray.
fn send(mut stdin: ChildStdin, input: Vec<u8>) {
    std::thread::spawn(move || {
        stdin.write_all(&input).ok();
    });
}

/// The head of the output, sent when the program closes it.
fn receive(mut stdout: ChildStdout) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        sender.send(read_head(&mut stdout)).ok();
    });
    receiver
}

pub(super) fn read_head(source: &mut impl Read) -> Vec<u8> {
    let mut head = Vec::new();
    source
        .by_ref()
        .take(MAX_ANSWER_BYTES)
        .read_to_end(&mut head)
        .ok();
    io::copy(source, &mut io::sink()).ok();
    head
}

fn has_ended_by(child: &mut Child, deadline: Instant) -> bool {
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            _ => return false,
        }
    }
}
