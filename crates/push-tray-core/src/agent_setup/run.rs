//! Runs a command of the bridge, such as `setup`, with a time limit, and reads what it prints.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// The most of the answer that is kept. The rest is read and thrown away.
const MAX_ANSWER_BYTES: u64 = 4096;

/// How often the program is looked at while it runs.
const POLL: Duration = Duration::from_millis(10);

/// How long a program that has answered may take to end. Then it is killed.
const GRACE: Duration = Duration::from_secs(2);

/// The most to wait for the reader after the program is gone. The closed pipe ends the
/// reader by itself, so this is only an upper limit, for a child of the program that still
/// holds the pipe. On a normal end the wait is over at once.
const LAST_CHANCE: Duration = Duration::from_secs(2);

/// Runs `<exe> --dir <folder> <name>`, gives it `input` and closes its standard input, and
/// returns the first line of its standard output (at most 4 KiB), as soon as it is whole.
/// `None` when it could not start or printed no line within `limit`.
///
/// A program that has answered is given `GRACE` to end, and is killed and reaped when it
/// does not: the answer is kept in every case, because the bridge stores the agent before
/// it prints. A program without an answer is killed at the limit.
///
/// The output is read while the program runs, so that a full pipe cannot stop it.
pub(crate) fn run(
    exe: &Path,
    (folder, name): (&Path, &str),
    input: Vec<u8>,
    limit: Duration,
) -> Option<Vec<u8>> {
    let mut child = command(exe, folder, name).spawn().ok()?;
    send(child.stdin.take().expect("standard input is piped"), input);
    let answer = receive(child.stdout.take().expect("standard output is piped"));
    let line = answer.recv_timeout(limit).ok();
    if line.is_none() || !has_ended_by(&mut child, Instant::now() + GRACE) {
        child.kill().ok();
    }
    child.wait().ok();
    // An answer can come between the limit and the kill: the closed pipe delivers it.
    line.or_else(|| answer.recv_timeout(LAST_CHANCE).ok())
}

pub(super) fn command(exe: &Path, folder: &Path, name: &str) -> Command {
    let mut command = crate::hidden_command(exe);
    command
        .arg("--dir")
        .arg(folder)
        .arg(name)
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

/// The first line of the output, sent when it is whole. The rest is read and thrown away,
/// so that a full pipe cannot stop the program.
fn receive(mut stdout: ChildStdout) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        sender.send(read_head(&mut stdout)).ok();
        io::copy(&mut stdout, &mut io::sink()).ok();
    });
    receiver
}

/// The bytes up to the first line break, at most 4 KiB. The source is left where it is.
pub(super) fn read_head(source: &mut impl Read) -> Vec<u8> {
    let mut head = Vec::new();
    BufReader::new(source.by_ref().take(MAX_ANSWER_BYTES))
        .read_until(b'\n', &mut head)
        .ok();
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
