//! XTR-015's cause: `examples/executor.sh` says that a step timed out before it gives the refusal
//! that ends the turn, also when the turn's heartbeat is refused first. The engine fails the
//! attempt at the step's deadline or later, and the heartbeat renews the lease on its own clock:
//! against the engine, a heartbeat refused between the deadline and the executor's report comes
//! only now and then. The stub engine here refuses the heartbeats once the work of the steps that
//! each turn names has started, which each step of `tests/step_timeout/steps.sh` writes to a file,
//! and, if the turn says so, once the deadline has passed or the executor has said that the step
//! timed out. The step `stubborn` holds the turn for 10 s after it is stopped, and one test stops
//! the step's timer before it wakes.

#[allow(dead_code)]
mod children;
#[path = "../../../vendor/foundation/crates/ironflowx-doors/tests/common/mod.rs"]
#[allow(dead_code)]
mod common;

use std::any::Any;
use std::fs::File;
use std::io::Read as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{KEY, Ready};
use ironflowx_core::{ErrorKind, Lease, Timestamp};
use ironflowx_doors::{Slot, router};
use ironflowx_proto::{BeginStepResponse, Claim, CompleteStepResponse, HeartbeatResponse, OpError};
use rustix::io::Errno;
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, WaitIdStatus, kill_process, kill_process_group, waitid,
};

const EXECUTOR_SH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/executor.sh");
const STEPS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/step_timeout/steps.sh");
const RUN: &str = "0190b5f0-0000-7000-8000-000000000015";

/// How long the executor has to perform every turn of a test and exit. The executor's own bounds
/// in the longest test, `the_timeout_is_reported_before_a_heartbeat_refused_after_it`, add up to
/// 19 s: per turn a deadline of 3 s or none, then 1 s to the next heartbeat, and in the second
/// turn 10 s to end the step's processes, so 4, 14 and 1 s. The rest is for a loaded machine's
/// calls.
const BOUND: Duration = Duration::from_secs(90);

/// A step of a turn: the function of `steps.sh` that does its work, and the seconds after its
/// begin of the deadline that the begin names, if any.
type Step = (&'static str, Option<u64>);

/// When the engine starts to refuse a turn's heartbeats: once the work of `started` steps of the
/// turn has started and what `after` names has come. The executor writes the deadline that a
/// step's begin names before it starts the step's work.
#[derive(Clone, Copy)]
struct Refuse {
    started: usize,
    after: After,
}

/// What the engine waits for, besides the steps started, before it refuses a turn's heartbeats.
#[derive(Clone, Copy)]
enum After {
    /// Nothing more.
    Started,
    /// The first deadline that a begin of the turn named.
    TheDeadline,
    /// The executor's line that says that a step of the turn timed out.
    TheTimeout,
}

/// Once the work of the turn's first step has started.
const ONCE_STARTED: Refuse = Refuse {
    started: 1,
    after: After::Started,
};

/// Once the work of the turn's first step has started and its deadline has passed.
const AFTER_THE_DEADLINE: Refuse = Refuse {
    started: 1,
    after: After::TheDeadline,
};

/// A run's turn: one claim of it.
struct Turn {
    steps: &'static [Step],
    refuse: Refuse,
}

/// What the engine has answered: the last turn's first deadline, the steps begun in each turn
/// claimed, the steps whose work had started before the last claim, and the heartbeats refused and
/// the releases asked for, in every turn.
#[derive(Default)]
struct Answered {
    deadline: Option<SystemTime>,
    begun: Vec<usize>,
    started_before: usize,
    refused: usize,
    released: usize,
}

/// What the engine refuses the heartbeats of turn `n`, from 1, with: each turn's has its own
/// text, so that a log line names the turn whose refusal it gives.
fn over(n: usize) -> String {
    format!("execution {n} is over")
}

fn timestamp(at: SystemTime) -> Timestamp {
    let millis = at.duration_since(UNIX_EPOCH).unwrap().as_millis();
    Timestamp::from_millis(millis.try_into().unwrap())
}

/// The engine behind the door. It grants a claim for each of `turns`, in order, whose run
/// performs the turn's steps with a heartbeat each second, and refuses the claim after the last
/// as an engine that stops does: the executor then exits 0. It answers each step's begin as the
/// turn says, each step's completion with `null`, and each heartbeat as the turn says. It refuses
/// a release as an engine does whose execution is over, and every other call as it refuses that
/// claim.
struct Engine {
    turns: &'static [Turn],
    answered: Mutex<Answered>,
    /// The executor's [`Files`], once it has started.
    files: OnceLock<Files>,
}

/// What the executor writes, for the engine to read.
#[derive(Clone, Debug)]
struct Files {
    /// Its stderr.
    log: PathBuf,
    /// The names of the steps whose work has started, a line each, from every turn.
    started: PathBuf,
}

/// Whether the executor has said, since its last claim, that a step timed out.
fn said_timeout(log: &Path) -> bool {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.rsplit_once("executor: claimed ")
        .is_some_and(|(_, turn)| turn.contains("executor: timeout: "))
}

/// The steps whose work has started, in every turn.
fn started(files: &Files) -> usize {
    let text = std::fs::read_to_string(&files.started).unwrap_or_default();
    text.lines().count()
}

impl Engine {
    /// The answer to a call of `operation`, as that operation's own answer type.
    fn answer(&self, operation: &str) -> Result<Box<dyn Any + Send>, OpError> {
        let mut answered = self.answered.lock().unwrap();
        let n = answered.begun.len();
        let now = SystemTime::now();
        match operation {
            "claim_run" => {
                let turn = self.turns.get(n).ok_or_else(stopping)?;
                answered.deadline = None;
                answered.begun.push(0);
                // The last turn's processes have ended: no more of its steps start.
                answered.started_before = self.files.get().map_or(0, started);
                let names: Vec<_> = turn.steps.iter().map(|(name, _)| *name).collect();
                let claim = Claim {
                    lease: Lease {
                        run: RUN.parse().unwrap(),
                        execution: u32::try_from(n + 1).unwrap(),
                    },
                    function: "steps".into(),
                    code: "v1".into(),
                    input: Some(serde_json::to_vec(&names).unwrap()),
                    lease_until: timestamp(now + Duration::from_secs(10)),
                    renew_after_seconds: 1,
                    event: None,
                };
                Ok(Box::new(Some(claim)))
            }
            "begin_step" => {
                let steps = self.turns[n - 1].steps;
                let (_, seconds) = steps.get(answered.begun[n - 1]).ok_or_else(stopping)?;
                answered.begun[n - 1] += 1;
                let at = seconds.map(|seconds| now + Duration::from_secs(seconds));
                if answered.deadline.is_none() {
                    answered.deadline = at;
                }
                let timeout_at = at.map(timestamp);
                Ok(Box::new(BeginStepResponse::Run {
                    attempt: 1,
                    timeout_at,
                }))
            }
            "complete_step" => Ok(Box::new(CompleteStepResponse::Completed {
                output: b"null".to_vec(),
            })),
            "heartbeat" => {
                let refuse = self.turns[n - 1].refuse;
                let files = self.files.get();
                let started = files.map_or(0, started);
                let refused = started.saturating_sub(answered.started_before) >= refuse.started
                    && match refuse.after {
                        After::Started => true,
                        After::TheDeadline => answered.deadline.is_some_and(|at| now >= at),
                        After::TheTimeout => files.is_some_and(|files| said_timeout(&files.log)),
                    };
                let result = if refused {
                    answered.refused += 1;
                    Err(conflict(n))
                } else {
                    Ok(timestamp(now + Duration::from_secs(10)))
                };
                Ok(Box::new(HeartbeatResponse {
                    results: vec![result],
                }))
            }
            "release_run" => {
                answered.released += 1;
                Err(conflict(n))
            }
            _ => Err(stopping()),
        }
    }
}

/// The refusal of a call on turn `n`'s lease, from 1, once its execution is over.
fn conflict(n: usize) -> OpError {
    OpError {
        kind: ErrorKind::Conflict,
        message: over(n),
        hint: None,
        reason: None,
    }
}

/// The refusal of an engine that stops, by its reason.
fn stopping() -> OpError {
    OpError {
        kind: ErrorKind::Unavailable,
        message: "the engine is stopping".into(),
        hint: None,
        reason: Some(OpError::ENGINE_STOPPING.into()),
    }
}

/// Each operation, by [`Engine::answer`]: the operations' types are in scope here.
mod operations {
    use ironflowx_core::Timestamp;
    use ironflowx_proto::*;

    use super::Engine;

    macro_rules! engine_operations {
        ($(
            $service:ident {
                $($method:ident $operation:ident: $request:ty | wire::$wire_request:ident
                    => $response:ty | $wire_response:ident,
                    scope $scope:ident, $effect:ident;)*
            }
        )*) => {
            impl Operations for Engine {
                $($(
                    async fn $method(&self, _: &Call, _: $request) -> Result<$response, OpError> {
                        let answer = self.answer(stringify!($method))?;
                        Ok(*answer.downcast().expect("the answer type of its operation"))
                    }
                )*)*
            }
        };
    }

    for_each_operation!(engine_operations);
}

/// The door, in front of an [`Engine`] of `turns`, on a port of its own, until it is dropped.
struct Door {
    url: String,
    engine: Arc<Engine>,
    _runtime: tokio::runtime::Runtime,
}

impl Door {
    fn serve(turns: &'static [Turn]) -> Self {
        let engine = Arc::new(Engine {
            turns,
            answered: Mutex::default(),
            files: OnceLock::new(),
        });
        let slot = Arc::new(Slot::starting());
        slot.open(engine.clone(), Ready(Arc::new(Mutex::new(Ok(())))));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let addr = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, router(slot)).await });
            addr
        });
        Self {
            url: format!("http://{addr}"),
            engine,
            _runtime: runtime,
        }
    }

    /// The steps begun in each turn claimed.
    fn begun(&self) -> Vec<usize> {
        self.engine.answered.lock().unwrap().begun.clone()
    }

    /// The last turn's first deadline, once a begin of it has named one.
    fn deadline(&self) -> Option<SystemTime> {
        self.engine.answered.lock().unwrap().deadline
    }

    /// The heartbeats refused, in every turn.
    fn refused(&self) -> usize {
        self.engine.answered.lock().unwrap().refused
    }

    /// The releases asked for, in every turn.
    fn released(&self) -> usize {
        self.engine.answered.lock().unwrap().released
    }
}

/// What `ps ARGS` prints, once it ends before `until`. The test fails if it does not, once ps is
/// killed and reaped.
fn ps(args: &[&str], until: SystemTime) -> String {
    let mut command = Command::new("ps");
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = children::spawn(command).unwrap();
    let mut stdout = child.stdout.take().expect("a pipe");
    // Read meanwhile, so that a long list does not fill the pipe and hold ps.
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    while child.try_wait().unwrap().is_none() {
        if SystemTime::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ps {args:?} still runs at the time it had");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    String::from_utf8_lossy(&reader.join().unwrap().unwrap()).into_owned()
}

/// `executor.sh` performing `steps.sh`, in a process group of its own: it ends the group, what
/// the executor started included, and reaps the executor, however the test ends. Only that reaps
/// it: until then the executor's ID, which is its group's, stays its own.
struct Executor {
    child: Child,
    files: Files,
    _dir: tempfile::TempDir,
}

impl Executor {
    fn start(url: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let files = Files {
            log: dir.path().join("stderr"),
            started: dir.path().join("started"),
        };
        let file = File::create(&files.log).unwrap();
        // It calls the CLI by name.
        let mut paths = vec![children::binary().parent().expect("a directory").to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let mut command = Command::new(EXECUTOR_SH);
        command
            .args(["steps@v1", STEPS, "10"])
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("IRONFLOWX_URL", url)
            .env("IRONFLOWX_KEY", KEY)
            .env("STEPS_STARTED", &files.started)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(file)
            .process_group(0);
        Self {
            child: children::spawn(command).unwrap(),
            files,
            _dir: dir,
        }
    }

    /// Its process group.
    fn group(&self) -> Pid {
        Pid::from_child(&self.child)
    }

    /// Stops the `sleep` of the timer of the step at work, once a begin has named a deadline and
    /// before that deadline, so that the timer wakes only when the turn is stopped. `step_work`
    /// runs it as `sleep SECONDS`, SECONDS the time to the deadline. Every other `sleep` of
    /// `executor.sh` and `steps.sh` here sleeps for one of [`FIXED`]: the heartbeats' 1 s
    /// included.
    fn stop_the_timer(&self, door: &Door) {
        /// The seconds of the other `sleep`s.
        const FIXED: [&str; 4] = ["600", "1", "0.1", "0.05"];
        let late = Instant::now() + BOUND;
        let deadline = loop {
            if let Some(at) = door.deadline() {
                break at;
            }
            assert!(Instant::now() < late, "no deadline named after {BOUND:?}");
            std::thread::sleep(Duration::from_millis(10));
        };
        // The sleep ends no earlier than the deadline: up to a second before it, the ID that ps
        // gave is still the sleep's when the signal comes.
        let search_by = deadline - Duration::from_secs(1);
        loop {
            let list = ps(&["-A", "-o", "pid=,pgid=,args="], search_by);
            for line in list.lines() {
                let words: Vec<_> = line.split_whitespace().collect();
                let [id, pgid, "sleep", seconds] = words[..] else {
                    continue;
                };
                if pgid.parse::<i32>().ok() != Some(self.group().as_raw_nonzero().get())
                    || seconds.parse::<f64>().is_err()
                    || FIXED.contains(&seconds)
                {
                    continue;
                }
                assert!(
                    SystemTime::now() < search_by,
                    "the timer's sleep found only a second before the deadline"
                );
                let pid = Pid::from_raw(id.parse().unwrap()).expect("a process ID");
                if kill_process(pid, Signal::STOP).is_err() {
                    continue;
                }
                // A signal is delivered after `kill` returns: the sleep has not woken once ps
                // says that it is stopped, before the deadline.
                while !ps(&["-o", "stat=", "-p", id], deadline).starts_with('T') {
                    assert!(
                        SystemTime::now() < deadline,
                        "the timer's sleep not stopped before the deadline"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                return;
            }
            assert!(
                SystemTime::now() < search_by,
                "no timer's sleep in group {:?} a second before the deadline",
                self.group()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// How it ended, once it ends within `within`: seen, and not reaped. A stop is no end.
    fn ends_within(&self, within: Duration) -> Option<WaitIdStatus> {
        let seen = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        let late = Instant::now() + within;
        while Instant::now() < late {
            let status = waitid(WaitId::Pid(self.group()), seen).unwrap();
            if let Some(status) =
                status.filter(|status| status.exited() || status.killed() || status.dumped())
            {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// What it has logged, a line each, without its `executor: `.
    fn log(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.files.log).unwrap();
        let lines = text.lines();
        lines
            .map(|line| line.strip_prefix("executor: ").unwrap_or(line).to_owned())
            .collect()
    }
}

impl Drop for Executor {
    /// It does not panic, and each wait has an end: a panic here while a panic unwinds would stop
    /// the whole test binary.
    fn drop(&mut self) {
        let group = self.group();
        // No process left in the group: the executor ended what it started.
        if let Err(e) = kill_process_group(group, Signal::KILL)
            && e != Errno::SRCH
        {
            eprintln!("the kill of group {group:?}: {e}");
        }
        let _ = self.child.kill();
        let late = Instant::now() + Duration::from_secs(10);
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() >= late {
                eprintln!(
                    "executor.sh, {}, still runs 10 s after its kill",
                    self.child.id()
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Runs `executor.sh` at a door that grants `turns`, until it exits 0: what it logged, and the
/// steps begun in each turn.
fn performs(turns: &'static [Turn]) -> (Vec<String>, Vec<usize>) {
    let (log, door) = performs_with(turns, |_, _| {});
    (log, door.begun())
}

/// [`performs`], with `meanwhile` called once the executor has started: what it logged, and the
/// door.
fn performs_with(
    turns: &'static [Turn],
    meanwhile: impl FnOnce(&Door, &Executor),
) -> (Vec<String>, Door) {
    let door = Door::serve(turns);
    let executor = Executor::start(&door.url);
    door.engine.files.set(executor.files.clone()).unwrap();
    meanwhile(&door, &executor);
    let status = executor.ends_within(BOUND);
    let log = executor.log();
    let status =
        status.unwrap_or_else(|| panic!("executor.sh still runs after {BOUND:?}: {log:#?}"));
    assert!(
        status.exit_status() == Some(0),
        "executor.sh: exit status {:?}, signal {:?}: {log:#?}",
        status.exit_status(),
        status.terminating_signal()
    );
    (log, door)
}

/// The lines of a claim of turn `n`, from 1.
fn claimed(n: usize) -> [String; 2] {
    ["claiming".into(), format!("claimed {RUN}.{n}")]
}

/// The executor's last lines, once the door refuses the claim after the last turn.
fn stops() -> [String; 3] {
    ["claiming", "the engine is stopping", "stopped"].map(String::from)
}

/// A heartbeat refused after the step's deadline is logged after the line that says that the step
/// timed out. In the first turn the engine refuses the heartbeats only once the executor has said
/// so, which it does once the step's timer has ended the work, as in XTR-015: `hang` sleeps longer
/// than `BOUND`, and nothing else ends it before the refusal. In the second the refusal comes after
/// the deadline, while the timer still ends the work: `stubborn` ignores SIGTERM, so the executor
/// ends it by SIGKILL, 10 s after the deadline, and says that the step timed out once the turn has
/// ended. Each turn starts with nothing that the last turn left: the second says that its own step
/// timed out, and the third, with no deadline, says that none did.
#[test]
fn the_timeout_is_reported_before_a_heartbeat_refused_after_it() {
    static TURNS: [Turn; 3] = [
        Turn {
            steps: &[("hang", Some(3))],
            refuse: Refuse {
                started: 1,
                after: After::TheTimeout,
            },
        },
        Turn {
            steps: &[("stubborn", Some(3))],
            refuse: AFTER_THE_DEADLINE,
        },
        Turn {
            steps: &[("hang", None)],
            refuse: ONCE_STARTED,
        },
    ];
    let (mut log, begun) = performs(&TURNS);
    // The turn's heartbeat and `step_overdue`'s can both be refused, and each refusal is logged.
    log.dedup_by(|a, b| a == b && a.starts_with("conflict: "));
    let expected: Vec<String> = [
        &claimed(1)[..],
        &[
            "timeout: step 1, hang".into(),
            format!("conflict: {}", over(1)),
        ],
        &claimed(2),
        &[
            "timeout: step 1, stubborn".into(),
            format!("conflict: {}", over(2)),
        ],
        &claimed(3),
        &[format!("conflict: {}", over(3))],
        &stops(),
    ]
    .concat();
    assert_eq!(
        log, expected,
        "the executor's log, each refusal once in a row"
    );
    assert_eq!(begun, [1, 1, 1], "the steps begun in each turn");
}

/// A heartbeat refused after the deadline, while the step's timer has yet to wake, is logged after
/// the line that says that the step timed out, which the executor then logs itself: the test stops
/// the timer's `sleep` before the deadline. The deadline is 10 s out, so that a loaded machine's ps
/// finds the sleep in time.
#[test]
fn a_heartbeat_refused_before_the_timer_wakes_says_that_the_step_timed_out() {
    static TURNS: [Turn; 1] = [Turn {
        steps: &[("hang", Some(10))],
        refuse: AFTER_THE_DEADLINE,
    }];
    let (log, door) = performs_with(&TURNS, |door, executor| executor.stop_the_timer(door));
    let begun = door.begun();
    let expected = [
        &claimed(1)[..],
        &[
            "timeout: step 1, hang".into(),
            format!("conflict: {}", over(1)),
        ],
        &stops(),
    ]
    .concat();
    assert_eq!(log, expected, "the executor's log");
    assert_eq!(begun, [1], "the steps begun");
}

/// A heartbeat refused before the step's deadline stops the turn at once, and says that no step
/// timed out.
#[test]
fn a_heartbeat_refused_before_the_deadline_stops_the_turn() {
    // Past `BOUND`: a turn that waits for the timer does not end in time.
    static TURNS: [Turn; 1] = [Turn {
        steps: &[("hang", Some(120))],
        refuse: ONCE_STARTED,
    }];
    let (log, begun) = performs(&TURNS);
    let expected = [
        &claimed(1)[..],
        &[format!("conflict: {}", over(1))],
        &stops(),
    ]
    .concat();
    assert_eq!(log, expected, "the executor's log");
    assert_eq!(begun, [1], "the steps begun");
}

/// A heartbeat refused before the step's deadline says that no step timed out, also when the
/// turn's stop takes past the deadline and the step's timer wakes in it: `stubborn` ignores
/// SIGTERM, so the executor ends it by SIGKILL, 10 s after it stops it. The refusal comes at the
/// first heartbeat after the work starts, about 1 s after the begin, and the deadline is 8 s out:
/// the executor has the rest to read it.
#[test]
fn a_heartbeat_refused_before_the_deadline_says_no_timeout_while_the_turn_stops_past_it() {
    static TURNS: [Turn; 1] = [Turn {
        steps: &[("stubborn", Some(8))],
        refuse: ONCE_STARTED,
    }];
    let (log, begun) = performs(&TURNS);
    let expected = [
        &claimed(1)[..],
        &[format!("conflict: {}", over(1))],
        &stops(),
    ]
    .concat();
    assert_eq!(log, expected, "the executor's log");
    assert_eq!(begun, [1], "the steps begun");
}

/// A heartbeat refused after the deadline of a step whose work ended in time stops the turn at
/// once, and says that no step timed out: the step at work then has no deadline.
#[test]
fn a_heartbeat_refused_after_a_step_that_ended_in_time_stops_the_turn() {
    static TURNS: [Turn; 1] = [Turn {
        steps: &[("quick", Some(5)), ("hang", None)],
        refuse: Refuse {
            started: 2,
            after: After::TheDeadline,
        },
    }];
    let (log, begun) = performs(&TURNS);
    let expected = [
        &claimed(1)[..],
        &[format!("conflict: {}", over(1))],
        &stops(),
    ]
    .concat();
    assert_eq!(log, expected, "the executor's log");
    assert_eq!(begun, [2], "the steps begun");
}

/// A SIGTERM after the engine has refused the turn's heartbeat gives nothing back: the execution
/// is over, and nothing more goes out on its lease. `stubborn` ignores SIGTERM, so the executor
/// ends it by SIGKILL, 10 s after it stops the turn, and the SIGTERM comes in that time.
#[test]
fn a_sigterm_after_a_refused_heartbeat_releases_nothing() {
    static TURNS: [Turn; 1] = [Turn {
        steps: &[("stubborn", None)],
        refuse: ONCE_STARTED,
    }];
    let (log, door) = performs_with(&TURNS, |door, executor| {
        let late = Instant::now() + BOUND;
        while door.refused() == 0 {
            assert!(
                Instant::now() < late,
                "no heartbeat refused after {BOUND:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        kill_process(executor.group(), Signal::TERM).unwrap();
    });
    let expected = [
        &claimed(1)[..],
        &[format!("conflict: {}", over(1)), "stopped".into()],
    ]
    .concat();
    assert_eq!(log, expected, "the executor's log");
    assert_eq!(door.released(), 0, "the releases asked for");
    assert_eq!(door.refused(), 1, "the heartbeats refused");
    assert_eq!(door.begun(), [1], "the steps begun");
}
