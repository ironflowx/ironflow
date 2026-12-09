//! One scenario's world: a fresh engine on the kit's clock, served through the door on loopback,
//! the subjects started against it, and what a scenario does to them and reads back.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::net::TcpListener;
use std::ops::{Index, IndexMut};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn};
use axum::response::IntoResponse as _;
use ironflowx_core::{ErrorKind, Lease, RunId, Scope};
use ironflowx_doors::{Slot, router};
use ironflowx_operations::{Engine, FireLimit};
use ironflowx_proto::{
    Call, CreateKeyRequest, EmitRequest, GetRunRequest, OpError, Operation, Operations as _,
    PutFunctionRequest, RelabelRunRequest, Run, RunStatus, StartRunRequest,
};
use serde_json::Value;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::clock::OffsetClock;
use super::kit_error;
use super::log::{Entry, Execution, Log, Recorded, name};
use super::subject::Subject;
use crate::EngineReadiness;
use crate::accept::Connections;
use crate::logging::public_text;

/// The function every scenario's runs are of.
pub const FUNCTION: &str = "kit";
/// The pair a subject is told to claim.
pub const PAIR: &str = "kit@v1";

/// How long the kit waits for a subject to do the next thing a scenario expects.
pub const PATIENCE: Duration = Duration::from_secs(20);
/// How long past a lease's `renew_after_seconds` the kit watches a subject that must send nothing
/// more on it: a heartbeat that still runs arrives within that, the one the log's grace lets by
/// included.
const SETTLE: Duration = Duration::from_secs(1);
/// How often a wait looks at whether its subjects still run.
const TICK: Duration = Duration::from_millis(100);
/// How long the kit's own door gives its connections to end.
const DOOR_DRAIN: Duration = Duration::from_secs(1);

/// Why a scenario stopped early: its subject failed it, or the kit itself could not go on.
#[derive(Debug)]
pub enum Halt {
    /// What the subject did that the scenario's rule forbids.
    Failed(String),
    Kit(OpError),
}

/// A failure of the scenario's rule: what the subject was observed to do.
pub fn failed(observed: impl Into<String>) -> Halt {
    Halt::Failed(observed.into())
}

impl From<OpError> for Halt {
    fn from(error: OpError) -> Self {
        Self::Kit(error)
    }
}

/// A scenario's step: its value, or the halt that ends the scenario.
pub type Played<T> = Result<T, Halt>;

/// The reply the door loses next: the first one it would send for this operation.
#[derive(Default)]
struct LostReply(Mutex<Option<Operation>>);

impl LostReply {
    fn is_of(lost: Option<Operation>, path: &str) -> bool {
        lost.is_some_and(|operation| path.strip_prefix('/') == Some(operation.rpc()))
    }

    /// Whether the call at `path` is one whose reply may be lost.
    fn awaits(&self, path: &str) -> bool {
        Self::is_of(*self.0.lock().expect("no holder panics"), path)
    }

    /// Takes the loss, when it is still there for the call at `path`: its reply is the one lost.
    fn take(&self, path: &str) -> bool {
        let mut lost = self.0.lock().expect("no holder panics");
        let taken = Self::is_of(*lost, path);
        if taken {
            *lost = None;
        }
        taken
    }
}

/// A subject process of a world, by the order the scenario started them in.
#[derive(Debug, Clone, Copy)]
pub struct SubjectId(usize);

/// What ends a wait before its time is up.
enum Early<'a> {
    Never,
    /// A subject the kit did not end has exited: the scenario fails, naming what it waited for.
    Failure(&'a str),
    /// This subject has exited: nothing more will come of it.
    Exit(SubjectId),
}

pub struct World {
    engine: Arc<Engine>,
    /// The kit's own calls, as the embedder `kit`: they pass no door and reach no log.
    kit: Call,
    clock: OffsetClock,
    pub log: Arc<Log>,
    lost: Arc<LostReply>,
    url: String,
    command: Arc<[OsString]>,
    subjects: Vec<Subject>,
    slot: Arc<Slot<Recorded, EngineReadiness>>,
    stop: CancellationToken,
    serving: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl World {
    /// Opens an engine in a fresh temporary directory and serves it on `127.0.0.1:0`.
    pub async fn open(command: Arc<[OsString]>) -> Result<Self, OpError> {
        let internal = |what: &str, e: &dyn std::fmt::Display| {
            kit_error(ErrorKind::Internal, format!("the kit cannot {what}: {e}"))
        };
        let dir = tempfile::tempdir().map_err(|e| internal("make its data directory", &e))?;
        let clock = OffsetClock::default();
        let opened = Engine::open(dir.path(), clock.clone(), None);
        let opened = opened.await.map_err(|e| internal("open its engine", &e))?;
        let engine = Arc::new(opened.engine);
        let kit = engine.embedder_call("kit").expect("a valid embedder name");
        let listener = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.set_nonblocking(true).map(|()| listener))
            .and_then(tokio::net::TcpListener::from_std)
            .map_err(|e| internal("listen on loopback", &e))?;
        let address = listener.local_addr();
        let address = address.map_err(|e| internal("listen on loopback", &e))?;

        let log = Arc::new(Log::default());
        let slot = Arc::new(Slot::starting());
        slot.open(
            Arc::new(Recorded::new(engine.clone(), log.clone())),
            EngineReadiness(engine.clone()),
        );
        let lost = Arc::new(LostReply::default());
        let losing = lost.clone();
        // As a proxy that fails once the engine has answered: the call ran, and its caller
        // gets no answer of the engine's (foundation's D124).
        let door = router(slot.clone()).layer(from_fn(move |request: Request, next: Next| {
            let lost = losing.clone();
            async move {
                let path = request.uri().path().to_owned();
                let tracked = lost.awaits(&path);
                let response = next.run(request).await;
                if tracked && response.status() == StatusCode::OK && lost.take(&path) {
                    StatusCode::BAD_GATEWAY.into_response()
                } else {
                    response
                }
            }
        }));
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let serving = tokio::spawn(async move {
            let mut connections = Connections::default();
            tokio::select! {
                never = connections.accept(&listener, &door) => match never {},
                () = stopped.cancelled() => {}
            }
            drop(listener);
            let deadline = tokio::time::Instant::now() + DOOR_DRAIN;
            connections.drain(deadline).await;
        });
        Ok(Self {
            engine,
            kit,
            clock,
            log,
            lost,
            url: format!("http://{address}"),
            command,
            subjects: Vec::new(),
            slot,
            stop,
            serving,
            _dir: dir,
        })
    }

    /// Stops the subjects, as the contract says they stop, then the door and the engine. Says
    /// which subject did not exit 0 on SIGTERM.
    pub async fn close(mut self) -> Vec<String> {
        let mut notes = Vec::new();
        for subject in &mut self.subjects {
            // One that has not called yet may not have started: it has nothing to stop.
            let key = Some(subject.key);
            let called = |entries: &[Entry]| entries.iter().any(|entry| entry.by == key);
            let stopped_before = subject.try_wait().is_some() || !self.log.read(called);
            let status = subject.stop().await;
            if !stopped_before && !status.is_some_and(|status| status.success()) {
                let how = status.map_or_else(
                    || "did not exit within 5 s of SIGTERM".to_owned(),
                    |status| format!("exited on SIGTERM with {status}"),
                );
                notes.push(format!("the subject {how}: the contract says exit 0"));
            }
        }
        // No claim's wait holds the door's drain up.
        self.engine.begin_drain();
        self.slot.drain();
        self.stop.cancel();
        let _ = self.serving.await;
        self.slot.close();
        if let Some(engine) = Arc::into_inner(self.engine) {
            engine.close().await;
        }
        notes
    }

    /// Puts the scenario's function, `definition` naming what differs from the defaults.
    pub async fn put(&self, code: &str, definition: PutFunctionRequest) -> Played<()> {
        self.put_function(FUNCTION, code, definition).await
    }

    /// Puts the function `name` under the code label `code`.
    pub async fn put_function(
        &self,
        name: &str,
        code: &str,
        definition: PutFunctionRequest,
    ) -> Played<()> {
        let put = PutFunctionRequest {
            name: name.into(),
            code: code.into(),
            ..definition
        };
        self.engine.put_function(&self.kit, put).await?;
        Ok(())
    }

    /// Starts a run of the scenario's function with `script`, a step script, as its input.
    pub async fn start(&self, script: &Value) -> Played<RunId> {
        self.start_run(FUNCTION, script).await
    }

    /// Starts a run of `function` with `script` as its input.
    pub async fn start_run(&self, function: &str, script: &Value) -> Played<RunId> {
        let start = StartRunRequest {
            function: function.into(),
            input: Some(script.to_string().into_bytes()),
            idempotency_key: None,
        };
        Ok(self.engine.start_run(&self.kit, start).await?.run_id)
    }

    /// Starts a process of the subject's command that is told to claim [`PAIR`].
    pub async fn subject(&mut self) -> Played<SubjectId> {
        self.subject_claiming(PAIR).await
    }

    /// Starts a process of the subject's command, with a key of its own that holds only
    /// `execute` and `functions` as its `IRONFLOWX_FUNCTIONS`.
    pub async fn subject_claiming(&mut self, functions: &str) -> Played<SubjectId> {
        let create = CreateKeyRequest {
            scopes: BTreeSet::from([Scope::Execute]),
            ..CreateKeyRequest::default()
        };
        let key = self.engine.create_key(&self.kit, create).await?.key;
        let started = Subject::start(&self.command, &self.url, &key, functions);
        let subject = started.map_err(|e| {
            let program = self.command[0].to_string_lossy();
            // The command is the caller's text, and it can hold a credential.
            let message = format!("cannot start the subject, {program}: {e}");
            kit_error(ErrorKind::Invalid, public_text(&message))
        })?;
        self.subjects.push(subject);
        Ok(SubjectId(self.subjects.len() - 1))
    }

    pub async fn run(&self, id: RunId) -> Played<Run> {
        let get = GetRunRequest {
            run_id: id.to_string(),
            ..GetRunRequest::default()
        };
        Ok(self.engine.get_run(&self.kit, get).await?)
    }

    /// Moves the run to another code label, whoever holds it.
    pub async fn relabel(&self, id: RunId, code: &str) -> Played<()> {
        let relabel = RelabelRunRequest {
            run_id: id.to_string(),
            code: code.into(),
            if_unheld: false,
        };
        self.engine.relabel_run(&self.kit, relabel).await?;
        Ok(())
    }

    /// Starts the engine's drain: claims answer `Unavailable` from now on.
    pub fn drain(&self) {
        self.engine.begin_drain();
    }

    /// Makes the door lose the next reply the engine gives to `operation`.
    pub fn lose_reply(&self, operation: Operation) {
        *self.lost.0.lock().expect("no holder panics") = Some(operation);
    }

    /// Jumps the clock forward and fires what is due then, so a timeout past its deadline fires
    /// at once, and a run past its due time or its lease's deadline is claimable.
    pub async fn jump(&self, seconds: u64) -> Played<()> {
        self.clock.advance(Duration::from_secs(seconds));
        self.engine.fire_due(FireLimit::MAX).await.map_err(|e| {
            let message = format!("the kit's engine cannot fire its timers: {e}");
            kit_error(ErrorKind::Internal, message)
        })?;
        // A waiting claim sleeps by the machine's time until its run is due: a commit wakes it
        // to read the clock again.
        let woken = EmitRequest {
            name: "kit.clock_jumped".into(),
            data: None,
            content_type: None,
            metadata: None,
            version: None,
            idempotency_key: None,
        };
        self.engine.emit(&self.kit, woken).await?;
        Ok(())
    }

    /// Fails when a subject the kit did not end has exited: nothing more will come of it.
    fn alive(&mut self, before: &str) -> Played<()> {
        for subject in &mut self.subjects {
            if let (false, Some(status)) = (subject.ended_by_kit, subject.try_wait()) {
                let observed = format!("the subject exited ({status}) before {before}");
                return Err(failed(observed));
            }
        }
        Ok(())
    }

    /// Waits up to `within` for the log to hold what `find` looks for, or for what ends the
    /// wait `early`.
    async fn wait<T>(
        &mut self,
        within: Duration,
        mut find: impl FnMut(&[Entry]) -> Option<T>,
        early: Early<'_>,
    ) -> Played<Option<T>> {
        let deadline = Instant::now() + within;
        loop {
            let mut changes = self.log.changes();
            if let Some(found) = self.log.read(&mut find) {
                return Ok(Some(found));
            }
            match early {
                Early::Never => {}
                Early::Failure(before) => self.alive(before)?,
                Early::Exit(subject) => {
                    if self[subject].try_wait().is_some() {
                        // Its last call may have arrived since the read above.
                        return Ok(self.log.read(&mut find));
                    }
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let _ = tokio::time::timeout(left.min(TICK), changes.changed()).await;
        }
    }

    /// Waits for a subject to do `what`, which `find` finds in the log; the scenario fails when
    /// it has not within `within`, or once a subject has exited instead.
    pub async fn seen<T>(
        &mut self,
        what: &str,
        within: Duration,
        find: impl FnMut(&[Entry]) -> Option<T>,
    ) -> Played<T> {
        match self.wait(within, find, Early::Failure(what)).await? {
            Some(found) => Ok(found),
            None => Err(failed(format!("no {what} within {} s", within.as_secs()))),
        }
    }

    /// Watches the log until `subject` exits, or for `within` when it runs on, and answers what
    /// `find` found in it, if anything: for a call that must not come.
    pub async fn watch_until_exit<T>(
        &mut self,
        subject: SubjectId,
        within: Duration,
        find: impl FnMut(&[Entry]) -> Option<T>,
    ) -> Played<Option<T>> {
        self.wait(within, find, Early::Exit(subject)).await
    }

    /// Waits for the run to end, completed or failed.
    pub async fn ended(&mut self, id: RunId, within: Duration) -> Played<Run> {
        let deadline = Instant::now() + within;
        let mut seen = None;
        loop {
            let get = GetRunRequest {
                run_id: id.to_string(),
                seen_journal_length: seen,
                wait_seconds: seen.map(|_| 1),
            };
            let run = self.engine.get_run(&self.kit, get).await?;
            if matches!(run.status, RunStatus::Completed | RunStatus::Failed) {
                return Ok(run);
            }
            self.alive("the run ended")?;
            if Instant::now() >= deadline {
                let status = status(run.status);
                let observed = format!("the run is {status} after {} s", within.as_secs());
                return Err(failed(observed));
            }
            seen = Some(run.journal_length);
        }
    }

    /// Checks that the subject stopped working on `lease` once the answer of the log's entry
    /// `over` ended its execution; `ended_by` says what that answer was. It watches for as long
    /// as a heartbeat that still ran would take to come.
    pub async fn stops(&mut self, lease: Lease, over: usize, ended_by: &str) -> Played<()> {
        let renew_after = self
            .log
            .execution(lease, |execution| execution.renew_after_seconds());
        let within = Duration::from_secs(renew_after) + SETTLE;
        let sent = self.wait(
            within,
            |entries| {
                let sent = Execution::of(entries, lease).after(over);
                sent.map(|entry| name(entry.operation))
            },
            Early::Never,
        );
        match sent.await? {
            Some(operation) => Err(failed(format!(
                "after {ended_by} the subject sent {operation} on its lease"
            ))),
            None => Ok(()),
        }
    }
}

impl Index<SubjectId> for World {
    type Output = Subject;

    fn index(&self, subject: SubjectId) -> &Subject {
        &self.subjects[subject.0]
    }
}

impl IndexMut<SubjectId> for World {
    fn index_mut(&mut self, subject: SubjectId) -> &mut Subject {
        &mut self.subjects[subject.0]
    }
}

/// A run's status, as the wire says it.
pub const fn status(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
    }
}
