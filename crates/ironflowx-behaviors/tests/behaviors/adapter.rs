//! What the steps of foundation's feature files call: an engine in the test's process, or the
//! `ironflowx` binary through the proto client, the door to foundation's vendored run steps.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cucumber::gherkin::{Feature, Scenario};
use ironflowx_core::{Clock, Timestamp};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, Client, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, CreatedKey, EmitBatchRequest,
    EmitBatchResponse, EmitRequest, EmitResponse, Environment, Event, EventPage, ExplainRunRequest,
    Explanation, FailRunRequest, FailRunResponse, FailStepRequest, FailStepResponse,
    ForkRunRequest, ForkRunResponse, Function, FunctionPage, GetEventRequest, GetFunctionRequest,
    GetRunJournalRequest, GetRunRequest, HeartbeatRequest, HeartbeatResponse, KeyPage,
    ListEnvironmentsRequest, ListEventsRequest, ListFunctionsRequest, ListKeysRequest,
    ListRunsRequest, OpError, Operations, PutFunctionRequest, PutFunctionResponse,
    RelabelRunRequest, RelabelRunResponse, ReleaseRunRequest, RevokeKeyRequest, Run, RunEnd,
    RunJournal, RunPage, StartRunRequest, StartRunResponse, Whoami, WhoamiRequest,
};

use super::binary::{Served as Binary, admin_key, client};
use super::output::Audit;
use super::start;
use super::wait::aside;

/// How many scenarios run at once against the binary, each with one of its own to start.
pub const BINARIES: usize = 8;

/// How long the read of `admin.key` may take, on a thread of its own: foundation's bound for the
/// file work of its run steps (foundation#434).
const READ: Duration = Duration::from_secs(60);

/// The tag `BEHAVIORS_TAG` names, without its `@`: `@XTR-007` for one scenario, or `@XTR`, on the
/// `Feature:` line, for all of `executors.feature`. The run takes only what carries it, and
/// foundation's `ci/stable.sh`, vendored, repeats such a run. Empty or unset, every scenario runs.
pub fn tag() -> Option<String> {
    let tag = std::env::var("BEHAVIORS_TAG").ok()?;
    let tag = tag.trim_start_matches('@');
    (!tag.is_empty()).then(|| tag.to_owned())
}

fn has(tags: &[String], tag: &str) -> bool {
    tags.iter().any(|t| t == tag)
}

/// Whether a tagged run takes a scenario: it carries the tag, or its feature does.
pub fn tagged(feature: &Feature, scenario: &Scenario) -> bool {
    tag().is_none_or(|tag| has(&feature.tags, &tag) || has(&scenario.tags, &tag))
}

/// Whether a scenario runs against the binary: not one tagged `@local`.
pub fn runs_remotely(scenario: &Scenario) -> bool {
    !has(&scenario.tags, "local")
}

/// Foundation's name for `BINARIES`, which its vendored runner uses.
pub const SERVED: usize = BINARIES;

/// The cases of foundation's run files that need the scenario's `ManualClock` to be the engine's
/// clock: they move it, or check a time against it. Foundation's door opens its engine on that
/// clock; the binary keeps the machine's, which no test moves. Each is an ID and, for an outline,
/// text of one of its example's steps. At the pin, through foundation's door opened on the
/// machine's clock instead, each of these but XPL-017 failed and every other case passed. TMR-006's
/// row and XPL-025 both passed against the binary in a review's run, as the comments on them say.
pub const CLOCK: &[(&str, &str)] = &[
    ("FUN-014", ""),
    ("EXE-002", ""),
    ("EXE-006", ""),
    ("EXE-015", ""),
    ("EXE-020", ""),
    ("EXE-021", ""),
    ("EXE-023", ""),
    ("EXE-025", ""),
    ("EXE-026", ""),
    ("EXE-028", ""),
    ("EXE-033", ""),
    ("EXE-036", "released the run"),
    ("EXE-044", ""),
    ("EXE-045", ""),
    ("JRN-001", ""),
    ("JRN-003", ""),
    ("JRN-004", ""),
    ("JRN-012", ""),
    // Its waiting read is sent first, and the step's outcome only once the scenario's clock has
    // signalled two admissions of that read, which the binary's engine, on the machine's clock in
    // another process, never does (foundation#384).
    ("JRN-021", ""),
    ("FRK-001", ""),
    ("FRK-010", ""),
    ("FRK-014", ""),
    ("FRK-016", ""),
    ("FRK-031", ""),
    ("FRK-032", ""),
    ("FRK-039", ""),
    ("FRK-042", ""),
    ("FRK-043", ""),
    ("XPL-002", ""),
    ("XPL-004", ""),
    ("XPL-006", ""),
    ("XPL-010", ""),
    // Not measured: it asserts a retry delay of about a second still holds, which a pause on the
    // machine's clock can outlast, as XPL-004 does.
    ("XPL-017", ""),
    ("XPL-013", "the run of XPL-010"),
    ("XPL-013", "the run of XPL-018"),
    ("XPL-018", ""),
    ("XPL-021", "to be retried, and the run was relabelled"),
    // sleep.feature: each whole case here moves the clock to a due time or checks one against it;
    // against the binary, each failed.
    ("TMR-001", ""),
    ("TMR-002", ""),
    ("TMR-003", ""),
    ("TMR-004", ""),
    ("TMR-005", ""),
    // 367 days ahead of the scenario's clock, which starts at 2027-01-15: once the machine's clock
    // passes 2027-01-16, the binary takes it as within its 366 days, and the refusal fails.
    ("TMR-006", "sleep_until 367 days ahead"),
    ("TMR-007", ""),
    ("TMR-009", ""),
    ("TMR-010", ""),
    ("XPL-022", ""),
    ("XPL-026", ""),
    // timeouts.feature: each built case that moves the clock to a deadline and fires; the binary's
    // clock does not move, and the test holds no engine of the binary's to fire.
    ("TMR-030", ""),
    ("TMR-031", ""),
    // Each step timeout case that fires, or checks a `timeout_at` against the scenario's clock;
    // against the binary, each failed (foundation#361).
    ("TMR-020", ""),
    ("TMR-021", ""),
    ("TMR-022", ""),
    ("TMR-023", ""),
    ("TMR-026", "timeout_at 10 seconds after the begin"),
    ("TMR-026", "timeout_at 30 seconds after the begin"),
    ("TMR-026", "timeout_at 60 seconds after the begin"),
    ("TMR-027", ""),
    ("TMR-029", ""),
    ("TMR-034", ""),
    ("XPL-023", ""),
    // The rest of the run timeout: each fires, or reads a deadline against the scenario's clock
    // (foundation#359). XPL-025 passed against the binary: it still answers the queued status, the
    // reason and the exact deadline, but its clock is a minute short of the deadline, so an
    // explanation past it goes untested there (run).
    ("TMR-032", ""),
    ("TMR-035", ""),
    ("TMR-036", ""),
    ("XPL-024", ""),
    ("XPL-025", ""),
    // A final step timeout: each fires the step's last attempt against the scenario's clock
    // (foundation#362).
    ("TMR-024", ""),
    ("TMR-025", ""),
];

/// Whether a case of foundation's run files can run on the binary: not `@local`, and not in
/// `CLOCK`.
pub fn on_binary(scenario: &Scenario) -> bool {
    let clock = CLOCK.iter().any(|(id, example)| {
        has(&scenario.tags, id)
            && scenario
                .steps
                .iter()
                .any(|step| step.value.contains(example))
    });
    runs_remotely(scenario) && !clock
}

/// Whether a case of foundation's run files runs: one the binary can run and that, in a tagged
/// run, carries the tag. Foundation's runner calls it, with `remote` always true here, and with no
/// feature: none of foundation's files has a tag on its `Feature:` line.
pub fn selected(scenario: &Scenario, remote: bool) -> bool {
    assert!(remote, "foundation's run files run against the binary only");
    on_binary(scenario) && tag().is_none_or(|tag| has(&scenario.tags, &tag))
}

/// How many binaries failed their stop and its key audit (TEN-3). Counted apart, since foundation's
/// runner takes a failed `@pending` case for one not built.
pub static STOPS_FAILED: AtomicUsize = AtomicUsize::new(0);

/// What foundation's run Worlds give its runner.
pub trait Served {
    fn set_remote(&mut self, remote: bool);
    fn take_ops(&mut self) -> Option<Adapter>;
}

pub enum Adapter {
    Engine(Engine),
    /// The binary, through the proto client.
    Door(Box<Remote>),
}

pub struct Remote {
    client: Client,
    served: Binary,
    data_dir: PathBuf,
    audit: Mutex<Audit>,
}

impl Remote {
    fn presented(&self, call: &Call) {
        if let Some(key) = call.key() {
            self.audit.lock().unwrap().presented(key);
        }
    }

    fn diagnostic(&self, error: &OpError) {
        self.audit.lock().unwrap().op_error(error);
    }
}

/// A started engine that its step can still fail to give to the World. Dropped, as in that step's
/// panic or with the output of the task that started it, it is killed at once, and a thread of its
/// own waits for its end: not the thread every scenario runs on. So a run that ends first leaves no
/// engine behind. If no thread starts, the wait is on the dropping thread, for an engine killed.
struct Starting(Option<Binary>);

impl Starting {
    /// The engine, lent while the step can still fail.
    fn served(&self) -> &Binary {
        self.0.as_ref().expect("an engine")
    }

    /// The engine, for the World: the step does nothing more that can fail.
    fn engine(mut self) -> Binary {
        self.0.take().expect("an engine")
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(mut engine) = self.0.take() {
            engine.kill();
            // If no thread starts, std drops the closure, and the engine with it, here.
            let _ = std::thread::Builder::new().spawn(move || drop(engine));
        }
    }
}

impl Adapter {
    /// Serves a fresh data directory: the adapter, and the key in `admin.key`.
    pub async fn served(data_dir: &Path) -> (Self, String) {
        let data_dir = data_dir.to_owned();
        // Started on the starter thread, as each process of the runner but the copy of a data
        // directory is, and waited for off the thread every scenario runs on.
        let dir = data_dir.clone();
        let start = tokio::task::spawn_blocking(move || {
            let served = start::blocking(move || Binary::start(&dir, "127.0.0.1:0"));
            served.ready();
            Starting(Some(served))
        });
        let starting = start.await.unwrap();
        // Off that thread too, with an end. The thread left at the bound holds only a path.
        let dir = data_dir.clone();
        let key = aside("the read of admin.key", READ, move || admin_key(&dir)).await;
        let client = client(&starting.served().url());
        let mut audit = Audit::default();
        audit.file_key(&key);
        let remote = Remote {
            client,
            served: starting.engine(),
            data_dir,
            audit: Mutex::new(audit),
        };
        (Self::Door(Box::new(remote)), key)
    }

    /// As [`Self::served`]: the binary keeps the machine's clock, not `clock`, so the cases that
    /// need the scenario's clock do not run (`CLOCK`).
    pub async fn served_on(data_dir: &Path, _clock: impl Clock) -> (Self, String) {
        Self::served(data_dir).await
    }

    /// As [`Self::served`]: foundation's "the engine is served with a host clock" serves its engine
    /// with `ironflowx-host`, for its timer driver and the machine's clock. The binary has both.
    /// TMR-038 is the one case that calls this.
    pub async fn hosted(data_dir: &Path) -> (Self, String) {
        Self::served(data_dir).await
    }

    /// The engine the test holds, to call what no door reaches, as `fire_due`. The binary's engine
    /// is not the test's: a case that fires is in `CLOCK`, so never runs against it.
    pub fn engine(&self) -> &Engine {
        match self {
            Self::Engine(engine) => engine,
            Self::Door(_) => unreachable!("a case that fires its timers is in CLOCK"),
        }
    }

    /// `close`, not a drop, of an engine: dropping joins the writer thread on the runtime.
    pub async fn close(self) {
        match self {
            Self::Engine(engine) => engine.close().await,
            Self::Door(remote) => {
                tokio::task::spawn_blocking(move || {
                    let Remote {
                        served,
                        data_dir,
                        audit,
                        ..
                    } = *remote;
                    served.stop(&data_dir, &audit.into_inner().unwrap());
                })
                .await
                .inspect_err(|_| _ = STOPS_FAILED.fetch_add(1, Ordering::Relaxed))
                .unwrap();
            }
        }
    }
}

macro_rules! either {
    ($($name:ident($request:ty) -> $answer:ty;)*) => {
        impl Operations for Adapter {
            $(async fn $name(&self, cx: &Call, req: $request) -> Result<$answer, OpError> {
                match self {
                    Self::Engine(engine) => engine.$name(cx, req).await,
                    Self::Door(remote) => {
                        remote.presented(cx);
                        remote.client.$name(cx, req).await.inspect_err(|error| remote.diagnostic(error))
                    }
                }
            })*

            async fn emit_batch(&self, cx: &Call, req: EmitBatchRequest) -> Result<EmitBatchResponse, OpError> {
                match self {
                    Self::Engine(engine) => engine.emit_batch(cx, req).await,
                    Self::Door(remote) => {
                        remote.presented(cx);
                        let answer = remote.client.emit_batch(cx, req).await;
                        let audit = remote.audit.lock().unwrap();
                        match &answer {
                            Ok(batch) => audit.batch(batch),
                            Err(error) => audit.op_error(error),
                        }
                        answer
                    }
                }
            }

            async fn heartbeat(&self, cx: &Call, req: HeartbeatRequest) -> Result<HeartbeatResponse, OpError> {
                match self {
                    Self::Engine(engine) => engine.heartbeat(cx, req).await,
                    Self::Door(remote) => {
                        remote.presented(cx);
                        let answer = remote.client.heartbeat(cx, req).await;
                        let audit = remote.audit.lock().unwrap();
                        match &answer {
                            Ok(renewed) => {
                                renewed.results.iter().filter_map(|r| r.as_ref().err()).for_each(|e| audit.op_error(e));
                            }
                            Err(error) => audit.op_error(error),
                        }
                        answer
                    }
                }
            }

            async fn create_key(&self, cx: &Call, req: CreateKeyRequest) -> Result<CreatedKey, OpError> {
                match self {
                    Self::Engine(engine) => engine.create_key(cx, req).await,
                    Self::Door(remote) => {
                        remote.presented(cx);
                        let answer = remote.client.create_key(cx, req).await;
                        match &answer {
                            Ok(created) => remote.audit.lock().unwrap().remember(created.key.expose()),
                            Err(error) => remote.diagnostic(error),
                        }
                        answer
                    }
                }
            }
        }
    };
}

either! {
    emit(EmitRequest) -> EmitResponse;
    get_event(GetEventRequest) -> Event;
    list_events(ListEventsRequest) -> EventPage;
    whoami(WhoamiRequest) -> Whoami;
    list_environments(ListEnvironmentsRequest) -> Vec<Environment>;
    list_keys(ListKeysRequest) -> KeyPage;
    revoke_key(RevokeKeyRequest) -> ();
    put_function(PutFunctionRequest) -> PutFunctionResponse;
    get_function(GetFunctionRequest) -> Function;
    list_functions(ListFunctionsRequest) -> FunctionPage;
    fork_run(ForkRunRequest) -> ForkRunResponse;
    start_run(StartRunRequest) -> StartRunResponse;
    get_run(GetRunRequest) -> Run;
    list_runs(ListRunsRequest) -> RunPage;
    get_run_journal(GetRunJournalRequest) -> RunJournal;
    relabel_run(RelabelRunRequest) -> RelabelRunResponse;
    explain_run(ExplainRunRequest) -> Explanation;
    claim_run(ClaimRunRequest) -> Option<Claim>;
    begin_step(BeginStepRequest) -> BeginStepResponse;
    complete_step(CompleteStepRequest) -> CompleteStepResponse;
    fail_step(FailStepRequest) -> FailStepResponse;
    complete_run(CompleteRunRequest) -> RunEnd;
    fail_run(FailRunRequest) -> FailRunResponse;
    release_run(ReleaseRunRequest) -> Timestamp;
}
