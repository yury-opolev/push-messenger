//! A scripted [`Backend`] for tests: records every call, emits the events a test asks
//! for and returns the results it queued. It proves the core runs without Coda.

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;

use crate::backend::{
    Answer, Backend, BackendCommand, BackendError, BackendEvent, BackendRequest, BackendStatus,
    Capability, CommandReply, ContactId, ContactInfo, ErrorKind, PendingMessages, PrepareOptions,
    Prepared, PromptImage, RequestKind, Responder, STEERING_IMAGES_UNSUPPORTED, StartOptions,
    Started, SteerOutcome, Taken, TextFormat, TurnSource, without_images,
};
use crate::messenger::wait;

/// Every capability a backend can have.
pub const ALL_CAPABILITIES: [Capability; 14] = [
    Capability::Steer,
    Capability::PlanApproval,
    Capability::Tasks,
    Capability::Sessions,
    Capability::Fork,
    Capability::Compact,
    Capability::Models,
    Capability::Effort,
    Capability::PermissionModes,
    Capability::Goal,
    Capability::AskAside,
    Capability::Schedules,
    Capability::Skills,
    Capability::AgentMessages,
];

struct Script {
    calls: Vec<(Instant, String)>,
    capabilities: BTreeSet<Capability>,
    starts: VecDeque<Result<Started, BackendError>>,
    /// The next starts wait for these before they return.
    start_holds: VecDeque<oneshot::Receiver<()>>,
    prepares: VecDeque<Result<Prepared, BackendError>>,
    /// The next prepares wait for these before they return.
    prepare_holds: VecDeque<oneshot::Receiver<()>>,
    executable: Option<PathBuf>,
    prompts: VecDeque<Result<(), BackendError>>,
    interrupts: VecDeque<BackendError>,
    steers: VecDeque<Result<SteerOutcome, BackendError>>,
    commands: VecDeque<Result<CommandReply, BackendError>>,
    /// The next commands wait for these before they return.
    command_holds: VecDeque<oneshot::Receiver<()>>,
    status: BackendStatus,
    pending: PendingMessages,
    engine_instance: Option<String>,
    sessions: u64,
    text_format: TextFormat,
    /// Takes the agent's contacts' texts too.
    accepts_contacts: bool,
    /// Each process has a goal from its start.
    starts_with_goal: bool,
    /// Who each contact prompt was from, in order.
    contact_infos: Vec<ContactInfo>,
    /// The next contact prompts wait for these before they are taken.
    prompt_holds: VecDeque<oneshot::Receiver<()>>,
    contact_holds: VecDeque<oneshot::Receiver<()>>,
    /// The next contact prompts, once taken, end only after these.
    contact_turns: VecDeque<oneshot::Receiver<()>>,
    /// Takes images with prompts and steers.
    accepts_images: bool,
    /// The images prompted or steered with, in order.
    images: Vec<PromptImage>,
    /// Takes images with steers too.
    steers_images: bool,
    /// The largest image it takes.
    max_image_bytes: usize,
}

/// A [`Backend`] a test scripts.
pub struct TestBackend {
    name: String,
    events: mpsc::UnboundedSender<BackendEvent>,
    script: Mutex<Script>,
    changed: Notify,
}

impl TestBackend {
    /// A backend named `name` with every capability, reporting through `events`.
    pub fn new(name: &str, events: mpsc::UnboundedSender<BackendEvent>) -> Self {
        Self {
            name: name.to_owned(),
            events,
            script: Mutex::new(Script {
                calls: Vec::new(),
                capabilities: ALL_CAPABILITIES.into_iter().collect(),
                starts: VecDeque::new(),
                start_holds: VecDeque::new(),
                prepares: VecDeque::new(),
                prepare_holds: VecDeque::new(),
                executable: None,
                prompts: VecDeque::new(),
                interrupts: VecDeque::new(),
                steers: VecDeque::new(),
                commands: VecDeque::new(),
                command_holds: VecDeque::new(),
                status: BackendStatus::default(),
                pending: PendingMessages::default(),
                engine_instance: Some("engine-1".to_owned()),
                sessions: 0,
                text_format: TextFormat::Plain,
                accepts_contacts: false,
                starts_with_goal: false,
                contact_infos: Vec::new(),
                prompt_holds: VecDeque::new(),
                contact_holds: VecDeque::new(),
                contact_turns: VecDeque::new(),
                accepts_images: false,
                images: Vec::new(),
                steers_images: true,
                max_image_bytes: push_sdk::MAX_IMAGE_BYTES,
            }),
            changed: Notify::new(),
        }
    }

    /// A backend named "Test" and the receiver of its events.
    pub fn channel() -> (Arc<Self>, mpsc::UnboundedReceiver<BackendEvent>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Arc::new(Self::new("Test", sender)), receiver)
    }

    pub fn set_capabilities(&self, capabilities: impl IntoIterator<Item = Capability>) {
        self.lock().capabilities = capabilities.into_iter().collect();
    }

    /// How the backend says it writes (plain unless set); the core reads it once.
    pub fn set_text_format(&self, format: TextFormat) {
        self.lock().text_format = format;
    }

    /// Takes contacts' texts (each recorded as `contact <id> <text>`); the core reads it
    /// once, at its start.
    pub fn set_accepts_contacts(&self, accepts: bool) {
        self.lock().accepts_contacts = accepts;
    }

    /// Each process it starts has a goal from the start.
    pub fn set_starts_with_goal(&self, starts: bool) {
        self.lock().starts_with_goal = starts;
    }

    /// Takes images: a prompt or steer with images is recorded as
    /// `prompt <text> [image/png 16 B, …]` and its images kept ([TestBackend::images]).
    /// Without (the default) it is prompted with the text and a note, as by default.
    pub fn set_accepts_images(&self, accepts: bool) {
        self.lock().accepts_images = accepts;
    }

    /// Takes images with steers too (the default); without, a steer with images is
    /// refused as [`STEERING_IMAGES_UNSUPPORTED`] (and recorded as `steer refused …`).
    pub fn set_steers_images(&self, steers: bool) {
        self.lock().steers_images = steers;
    }

    /// The largest image it takes (by default push-sdk's limit).
    pub fn set_max_image_bytes(&self, max: usize) {
        self.lock().max_image_bytes = max;
    }

    /// The images prompted or steered with so far, in order.
    pub fn images(&self) -> Vec<PromptImage> {
        self.lock().images.clone()
    }

    /// The engine instance the next starts report.
    pub fn set_engine_instance(&self, instance: Option<&str>) {
        self.lock().engine_instance = instance.map(str::to_owned);
    }

    /// The next start returns `result` (later ones succeed again).
    pub fn next_start(&self, result: Result<Started, BackendError>) {
        self.lock().starts.push_back(result);
    }

    /// The next start fails with `kind`.
    pub fn fail_next_start(&self, kind: ErrorKind) {
        self.next_start(Err(error("initialize", kind)));
    }

    /// The next start (recorded at once) returns only once the sender is used or
    /// dropped; its result is taken then.
    pub fn hold_next_start(&self) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.lock().start_holds.push_back(hold);
        release
    }

    /// The next `prepare_restart` returns `result`; unscripted ones are
    /// [`ErrorKind::Unsupported`].
    pub fn next_prepare(&self, result: Result<Prepared, BackendError>) {
        self.lock().prepares.push_back(result);
    }

    /// The next `prepare_restart` (recorded at once) returns only once the sender is used
    /// or dropped; its result is taken then.
    pub fn hold_next_prepare(&self) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.lock().prepare_holds.push_back(hold);
        release
    }

    /// The program file [`Backend::executable`] reports.
    pub fn set_executable(&self, path: Option<PathBuf>) {
        self.lock().executable = path;
    }

    pub fn next_prompt(&self, result: Result<(), BackendError>) {
        self.lock().prompts.push_back(result);
    }

    pub fn fail_next_interrupt(&self) {
        let failed = error("session/cancel", ErrorKind::Unsupported);
        self.lock().interrupts.push_back(failed);
    }

    pub fn next_steer(&self, result: Result<SteerOutcome, BackendError>) {
        self.lock().steers.push_back(result);
    }

    pub fn next_command(&self, result: Result<CommandReply, BackendError>) {
        self.lock().commands.push_back(result);
    }

    /// The next command (recorded at once) returns only once the sender is used or
    /// dropped; its result is taken then.
    pub fn hold_next_command(&self) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.lock().command_holds.push_back(hold);
        release
    }

    pub fn set_status(&self, status: BackendStatus) {
        self.lock().status = status;
    }

    /// What the next `pending_messages` returns.
    pub fn set_pending(&self, pending: PendingMessages) {
        self.lock().pending = pending;
    }

    /// Reports `event` to the core.
    pub fn emit(&self, event: BackendEvent) {
        let _ = self.events.send(event);
    }

    pub fn turn_started(&self, source: TurnSource) {
        self.emit(BackendEvent::TurnStarted { source });
    }

    pub fn text(&self, delta: &str) {
        self.emit(BackendEvent::TextDelta(delta.to_owned()));
    }

    pub fn turn_ended(&self, interrupted: bool) {
        self.emit(BackendEvent::TurnEnded { interrupted });
    }

    /// Asks the owner `kind`; the receiver gets the answer (an error: declined).
    pub fn request(&self, kind: RequestKind) -> oneshot::Receiver<Answer> {
        let (responder, answer) = Responder::new();
        self.emit(BackendEvent::Request(BackendRequest {
            kind,
            is_cut: false,
            responder,
        }));
        answer
    }

    /// Every call so far, such as `"start folder=… session=None mode=default"`,
    /// `"prompt hi"`, `"steer x"`.
    pub fn calls(&self) -> Vec<String> {
        self.lock()
            .calls
            .iter()
            .map(|(_, call)| call.clone())
            .collect()
    }

    /// The next prompt returns only once the sender is used or dropped, as one that
    /// returns when its turn ends.
    pub fn hold_next_prompt(&self) -> oneshot::Sender<()> {
        let (end, turn) = oneshot::channel();
        self.lock().prompt_holds.push_back(turn);
        end
    }

    /// The next contact prompt is taken only once the sender is used or dropped.
    pub fn hold_next_contact(&self) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.lock().contact_holds.push_back(hold);
        release
    }

    /// The turn of the next contact prompt ends only once the sender is used or dropped.
    pub fn hold_next_contact_turn(&self) -> oneshot::Sender<()> {
        let (end, turn) = oneshot::channel();
        self.lock().contact_turns.push_back(turn);
        end
    }

    /// Who each contact prompt so far was from, in order.
    pub fn contact_infos(&self) -> Vec<ContactInfo> {
        self.lock().contact_infos.clone()
    }

    /// Every call with the (tokio) time it was made.
    pub fn timed_calls(&self) -> Vec<(Instant, String)> {
        self.lock().calls.clone()
    }

    /// Waits until a call starting with `prefix` was made `count` times; panics after 60 s.
    pub async fn wait_for(&self, prefix: &str, count: usize) {
        let what = format!("{count} × {prefix:?}");
        wait(&self.changed, &what, || {
            self.calls()
                .iter()
                .filter(|call| call.starts_with(prefix))
                .count()
                >= count
        })
        .await;
    }

    fn record(&self, call: String) {
        self.lock().calls.push((Instant::now(), call));
        self.changed.notify_waiters();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `image/png 16 B, image/gif 9 B`.
fn described(images: &[PromptImage]) -> String {
    images
        .iter()
        .map(|image| format!("{} {} B", image.media_type, image.bytes.len()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A [`BackendError`] of `kind` from `method`.
pub fn error(method: &str, kind: ErrorKind) -> BackendError {
    let (code, message) = match kind {
        ErrorKind::Busy => ("-32603", "busy"),
        ErrorKind::SessionNotFound => ("-32002", "session not found"),
        ErrorKind::NotRunning => ("exited", "not running"),
        ErrorKind::Refused => ("refused", "refused"),
        ErrorKind::Unsupported => ("-32601", "method not found"),
        ErrorKind::RestartPending => ("-32016", "restart pending"),
        ErrorKind::Other => ("-32000", "failed"),
    };
    BackendError {
        method: method.to_owned(),
        code: code.to_owned(),
        message: message.to_owned(),
        kind,
    }
}

#[async_trait::async_trait]
impl Backend for TestBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn capabilities(&self) -> BTreeSet<Capability> {
        self.lock().capabilities.clone()
    }

    fn text_format(&self) -> TextFormat {
        self.lock().text_format
    }

    async fn start(&self, options: StartOptions) -> Result<Started, BackendError> {
        self.record(format!(
            "start folder={} session={} mode={}{}{}",
            options.folder.display(),
            options.session.as_deref().unwrap_or("None"),
            options.permission_mode,
            if options.restore { " restore=true" } else { "" },
            if options.recorded {
                " recorded=true"
            } else {
                ""
            },
        ));
        let hold = self.lock().start_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        let mut script = self.lock();
        if let Some(result) = script.starts.pop_front() {
            return result;
        }
        let session_id = match options.session {
            Some(id) => id,
            None => {
                script.sessions += 1;
                // As Coda does it: a second new session comes with a new process.
                if script.sessions > 1
                    && let Some(engine) = &mut script.engine_instance
                {
                    engine.push('\'');
                }
                format!("session-{}", script.sessions)
            }
        };
        Ok(Started {
            session_id,
            engine_instance: script.engine_instance.clone(),
            version: Some("1.0".to_owned()),
            restored: None,
        })
    }

    fn set_recorded(&self, recorded: bool) {
        self.record(format!("recorded {recorded}"));
    }

    async fn stop(&self) {
        self.record("stop".to_owned());
    }

    fn accepts_contacts(&self) -> bool {
        self.lock().accepts_contacts
    }

    /// The preview of a request for the tool `send_message`.
    fn message_recipient(&self, request: &RequestKind) -> Option<String> {
        match request {
            RequestKind::Permission { tool, preview } if tool == "send_message" => {
                Some(preview.clone())
            }
            _ => None,
        }
    }

    fn starts_with_goal(&self) -> bool {
        self.lock().starts_with_goal
    }

    async fn contact_prompt(
        &self,
        contact: ContactId,
        info: ContactInfo,
        text: &str,
        taken: Taken,
    ) -> Result<(), BackendError> {
        let hold = self.lock().contact_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        self.lock().contact_infos.push(info);
        self.record(format!("contact {} {text}", contact.0));
        drop(taken);
        let turn = self.lock().contact_turns.pop_front();
        if let Some(turn) = turn {
            let _ = turn.await;
        }
        Ok(())
    }

    async fn prompt(&self, text: &str) -> Result<(), BackendError> {
        self.record(format!("prompt {text}"));
        let hold = self.lock().prompt_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        self.lock().prompts.pop_front().unwrap_or(Ok(()))
    }

    async fn steer(&self, text: &str) -> Result<SteerOutcome, BackendError> {
        self.record(format!("steer {text}"));
        self.lock()
            .steers
            .pop_front()
            .unwrap_or(Ok(SteerOutcome::Accepted))
    }

    fn accepts_images(&self) -> bool {
        self.lock().accepts_images
    }

    fn steers_images(&self) -> bool {
        self.lock().steers_images
    }

    fn max_image_bytes(&self) -> usize {
        self.lock().max_image_bytes
    }

    async fn prompt_with_images(
        &self,
        text: &str,
        images: &[PromptImage],
    ) -> Result<(), BackendError> {
        if !self.accepts_images() {
            return self.prompt(&without_images(text, images.len())).await;
        }
        self.record(format!("prompt {text} [{}]", described(images)));
        let mut script = self.lock();
        script.images.extend_from_slice(images);
        script.prompts.pop_front().unwrap_or(Ok(()))
    }

    async fn steer_with_images(
        &self,
        text: &str,
        images: &[PromptImage],
    ) -> Result<SteerOutcome, BackendError> {
        if !self.accepts_images() {
            return self.steer(&without_images(text, images.len())).await;
        }
        if !self.steers_images() {
            self.record(format!("steer refused {text} [{}]", described(images)));
            return Ok(SteerOutcome::Rejected(
                STEERING_IMAGES_UNSUPPORTED.to_owned(),
            ));
        }
        self.record(format!("steer {text} [{}]", described(images)));
        let mut script = self.lock();
        script.images.extend_from_slice(images);
        script
            .steers
            .pop_front()
            .unwrap_or(Ok(SteerOutcome::Accepted))
    }

    async fn interrupt(&self) -> Result<(), BackendError> {
        self.record("interrupt".to_owned());
        self.lock().interrupts.pop_front().map_or(Ok(()), Err)
    }

    async fn command(&self, command: BackendCommand) -> Result<CommandReply, BackendError> {
        self.record(format!("command {command:?}"));
        let hold = self.lock().command_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        self.lock().commands.pop_front().unwrap_or_else(|| {
            Ok(CommandReply {
                text: "ok".to_owned(),
                session: None,
            })
        })
    }

    async fn status(&self) -> Result<BackendStatus, BackendError> {
        self.record("status".to_owned());
        Ok(self.lock().status.clone())
    }

    async fn pending_messages(
        &self,
        after: Option<u64>,
        engine_instance: Option<&str>,
    ) -> Result<PendingMessages, BackendError> {
        self.record(format!(
            "pending after={} engine={}",
            after.map_or("None".to_owned(), |cursor| cursor.to_string()),
            engine_instance.unwrap_or("None"),
        ));
        Ok(std::mem::take(&mut self.lock().pending))
    }

    async fn prepare_restart(&self, options: PrepareOptions) -> Result<Prepared, BackendError> {
        self.record(format!(
            "prepare drain={} delivered={}",
            options.drain.as_millis(),
            options
                .delivered_cursor
                .map_or("None".to_owned(), |cursor| cursor.to_string()),
        ));
        let hold = self.lock().prepare_holds.pop_front();
        if let Some(hold) = hold {
            let _ = hold.await;
        }
        self.lock()
            .prepares
            .pop_front()
            .unwrap_or_else(|| Err(error("session/prepareRestart", ErrorKind::Unsupported)))
    }

    fn executable(&self) -> Option<PathBuf> {
        self.lock().executable.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::backend::PermissionMode;

    fn options(session: Option<&str>) -> StartOptions {
        StartOptions {
            folder: PathBuf::from("work"),
            session: session.map(str::to_owned),
            permission_mode: PermissionMode::Default,
            restore: false,
            recorded: false,
        }
    }

    #[tokio::test]
    async fn restores_and_prepares_are_recorded_and_scripted() {
        let (backend, _events) = TestBackend::channel();
        let error = backend
            .prepare_restart(PrepareOptions {
                drain: Duration::from_secs(2),
                reason: Some("upgrade".into()),
                delivered_cursor: Some(4),
            })
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        let prepared = Prepared {
            drained: false,
            interrupted_tasks: 1,
            ..Prepared::default()
        };
        backend.next_prepare(Ok(prepared.clone()));
        assert_eq!(
            backend
                .prepare_restart(PrepareOptions {
                    drain: Duration::from_millis(1500),
                    ..PrepareOptions::default()
                })
                .await,
            Ok(prepared)
        );
        let mut restore = options(Some("s"));
        restore.restore = true;
        backend.start(restore).await.unwrap();
        assert_eq!(
            backend.calls(),
            [
                "prepare drain=2000 delivered=4",
                "prepare drain=1500 delivered=None",
                "start folder=work session=s mode=default restore=true",
            ]
        );
        assert_eq!(backend.executable(), None);
        backend.set_executable(Some(PathBuf::from("coda.exe")));
        assert_eq!(backend.executable(), Some(PathBuf::from("coda.exe")));
    }

    #[tokio::test]
    async fn starts_record_and_follow_the_script() {
        let (backend, _events) = TestBackend::channel();
        let started = backend.start(options(None)).await.unwrap();
        assert_eq!(started.session_id, "session-1");
        assert_eq!(
            backend.start(options(Some("s"))).await.unwrap().session_id,
            "s"
        );
        backend.fail_next_start(ErrorKind::SessionNotFound);
        let error = backend.start(options(Some("x"))).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::SessionNotFound);
        assert_eq!(
            backend.calls(),
            [
                "start folder=work session=None mode=default",
                "start folder=work session=s mode=default",
                "start folder=work session=x mode=default",
            ]
        );
    }

    #[tokio::test]
    async fn requests_carry_their_answers_back() {
        let (backend, mut events) = TestBackend::channel();
        let answer = backend.request(RequestKind::Plan { plan: "p".into() });
        let Some(BackendEvent::Request(request)) = events.recv().await else {
            panic!("a request");
        };
        request.responder.answer(Answer::Plan(true));
        assert_eq!(answer.await, Ok(Answer::Plan(true)));
    }

    #[tokio::test]
    async fn scripted_results_come_once() {
        let (backend, _events) = TestBackend::channel();
        backend.next_prompt(Err(error("session/prompt", ErrorKind::Busy)));
        backend.next_steer(Ok(SteerOutcome::TurnEnding));
        assert_eq!(backend.prompt("a").await.unwrap_err().kind, ErrorKind::Busy);
        assert_eq!(backend.prompt("b").await, Ok(()));
        assert_eq!(backend.steer("c").await, Ok(SteerOutcome::TurnEnding));
        assert_eq!(backend.steer("d").await, Ok(SteerOutcome::Accepted));
        backend.wait_for("steer", 2).await;
    }
}
