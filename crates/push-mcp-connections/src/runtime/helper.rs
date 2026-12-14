use super::*;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};

impl Manager {
    pub(super) async fn stop_helper(&self, c: &Connection) {
        if let Some((cancel, task)) = c.helper.lock().await.take() {
            cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        }
        let mut s = c.session.lock().await;
        s.generation.cancel();
        s.target = None;
    }

    pub(super) async fn start_helper(self: &Arc<Self>, c: Arc<Connection>) {
        let mut current = c.helper.lock().await;
        if current.as_ref().is_some_and(|(_, t)| !t.is_finished()) {
            return;
        }
        let cancel = self.cancel.child_token();
        let stopped = cancel.clone();
        let weak = Arc::downgrade(self);
        let connection = c.clone();
        let task = tokio::spawn(async move {
            let c = connection;
            let Mode::Helper {
                command,
                args,
                ready,
            } = &c.config.mode
            else {
                return;
            };
            let mut failures = 0u32;
            loop {
                if stopped.is_cancelled() {
                    return;
                }
                let Some(m) = weak.upgrade() else { return };
                {
                    let mut s = lock(&c.status);
                    s.state = State::Starting;
                    s.error = None;
                }
                // Holding the reservation until immediately before spawn minimizes the
                // unavoidable port handoff race; the authenticated front door never
                // trusts an arbitrary host supplied by the helper.
                let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
                    Ok(l) => l,
                    Err(_) => return,
                };
                let port = listener
                    .local_addr()
                    .map(|a| a.port())
                    .unwrap_or(0)
                    .to_string();
                let target = format!("http://127.0.0.1:{port}{}", ready.http_path);
                let mut cmd = tokio::process::Command::new(command);
                cmd.args(args.iter().map(|a| a.replace("{port}", &port)))
                    .env_remove(crate::LINK_ENV)
                    .env_remove("PUSH_BRIDGE_TOOLS_TOKEN")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                // Do not CREATE_NO_WINDOW: helpers must be able to show their own
                // browser/broker UI in this user's interactive desktop session.
                drop(listener);
                if let Ok(mut child) = cmd.spawn() {
                    let mut readers = Vec::new();
                    if let Some(stdout) = child.stdout.take() {
                        readers.push(tokio::spawn(capture(stdout, c.clone())));
                    }
                    if let Some(stderr) = child.stderr.take() {
                        readers.push(tokio::spawn(capture(stderr, c.clone())));
                    }
                    let deadline =
                        tokio::time::Instant::now() + Duration::from_secs(ready.timeout_s);
                    let mut ready_at = None;
                    loop {
                        if stopped.is_cancelled() {
                            let _ = child.kill().await;
                            break;
                        }
                        if child.try_wait().ok().flatten().is_some() {
                            break;
                        }
                        if ready_at.is_none() {
                            let probe = tokio::select! {
                                _=stopped.cancelled()=>None,
                                r=m.client.get(&target).timeout(Duration::from_millis(500)).send()=>r.ok()
                            };
                            if probe.is_some_and(|r| r.status().is_success()) {
                                {
                                    let mut s = c.session.lock().await;
                                    s.generation = CancellationToken::new();
                                    s.target = Some(format!("http://127.0.0.1:{port}/"));
                                }
                                {
                                    let mut s = lock(&c.status);
                                    s.state = State::Ready;
                                    s.error = None;
                                }
                                ready_at = Some(tokio::time::Instant::now());
                            } else if tokio::time::Instant::now() >= deadline {
                                let _ = child.kill().await;
                                break;
                            }
                        }
                        tokio::select! {_=stopped.cancelled()=>{let _=child.kill().await;break;},_=tokio::time::sleep(Duration::from_millis(200))=>{}}
                    }
                    for reader in readers {
                        reader.abort();
                    }
                    if ready_at.is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
                        failures = 0;
                    }
                }
                {
                    let mut s = c.session.lock().await;
                    s.generation.cancel();
                    s.target = None;
                }
                if stopped.is_cancelled() {
                    return;
                }
                m.fail(
                    &c,
                    State::Failing,
                    "helper exited or did not become ready; retrying with backoff",
                );
                failures = failures.saturating_add(1);
                drop(m);
                tokio::select! {_=stopped.cancelled()=>return,_=tokio::time::sleep(backoff(failures))=>{}}
            }
        });
        *current = Some((cancel, task));
        drop(current);
        // Readiness is awaited by the global 30 s startup bound, not by the UI thread.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while lock(&c.status).state == State::Starting && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn backoff(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.saturating_sub(1).min(6))
}

async fn capture(reader: impl tokio::io::AsyncRead + Unpin, c: Arc<Connection>) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        // Never allocate unbounded lines from a misbehaving child.
        use tokio::io::AsyncReadExt;
        line.clear();
        let read = (&mut reader).take(2048).read_until(b'\n', &mut line).await;
        if !matches!(read,Ok(n) if n>0) {
            return;
        }
        let text = String::from_utf8_lossy(&line);
        let lower = text.to_ascii_lowercase();
        let safe = if [
            "token",
            "bearer",
            "secret",
            "password",
            "authorization",
            "code=",
            "eyj",
        ]
        .iter()
        .any(|word| lower.contains(word))
        {
            "[credential-bearing helper output redacted]".into()
        } else {
            text.chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .take(512)
                .collect()
        };
        let mut status = lock(&c.status);
        status.output.push(safe);
        if status.output.len() > 50 {
            status.output.remove(0);
        }
    }
}
