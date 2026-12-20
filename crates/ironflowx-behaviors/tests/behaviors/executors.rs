//! `executors.feature` on the `ironflowx` binary: each reference executor, today's in `examples/`
//! and release 0.5's in `ci/fixtures/executors-v0.5/`, run as a child process in a process group of
//! its own, performs the scenario's function, a `.sh` and a `.py` file in `executors/`.

use std::fmt;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cucumber::gherkin::Scenario;
use cucumber::writer::Stats as _;
use cucumber::{World, given, then, when};
use ironflowx_core::{Scope, Secret};
use ironflowx_proto::{
    Call, Client, CreateKeyRequest, EmitRequest, GetRunJournalRequest, GetRunRequest, JournalEntry,
    JournalKind, ListRunsRequest, OpError, Operations as _, PutFunctionRequest, RelabelRunRequest,
    Run, RunStatus, StartRunRequest,
};
use rustix::io::Errno;
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, WaitIdStatus, kill_process, kill_process_group,
    test_kill_process, waitid,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::binary::{MARGIN, STOP, Served, admin_key, anchor, client, command, ready_at};
use super::output::Audit;
use super::start::{self, Command, Io, Process};
use super::wait::{poll, timed, within};
use super::watchdog::{self, Begun, Sleep, Started, Watchdog};

/// Longer than a lapsed 60-second lease and a claim's 20-second wait.
const LATE: Duration = Duration::from_secs(150);

/// How long a run of the feature with one executor may take; it takes about a minute.
const FEATURE: Duration = Duration::from_secs(600);

/// How long a scenario's teardown may take, with more for each reap it waits for: `REAP` for each
/// of its executors, `start::REAP` for each engine that `serve` killed, and `watchdog::DROPPED` for
/// the `Sleep` of each engine. It is longer than the waits of its engine's stop together (`STOP`,
/// with the copies of its two directory audits), with `MARGIN`.
const TEARDOWN: Duration = STOP.saturating_add(MARGIN);

/// An executor or an engine that has exited or was killed: seen, and not reaped. Until the
/// teardown reaps it, its ID is its own, and an executor's is its group's too, so no scenario step
/// reaps one. On macOS `waitid` gives a stopped child too, which these options do not ask for
/// (`end`).
pub const SEEN: WaitIdOptions = WaitIdOptions::EXITED
    .union(WaitIdOptions::NOHANG)
    .union(WaitIdOptions::NOWAIT);

/// How the process `pid`, a child, ended, if it has: seen, and not reaped. A stop is no end.
fn end(pid: Pid) -> Option<WaitIdStatus> {
    let status = waitid(WaitId::Pid(pid), SEEN).unwrap();
    status.filter(|status| status.exited() || status.killed() || status.dumped())
}

/// Whether the process `pid`, a child, runs, and how it ended if it does not.
fn state(pid: Pid) -> String {
    match waitid(WaitId::Pid(pid), SEEN | WaitIdOptions::STOPPED) {
        Ok(None) => "running".to_owned(),
        Ok(Some(status)) if status.stopped() => "stopped".to_owned(),
        Ok(Some(status)) => match (status.exit_status(), status.terminating_signal()) {
            (Some(code), _) => format!("exited with {code}"),
            (None, signal) => format!("ended by signal {}", signal.unwrap_or_default()),
        },
        Err(e) => format!("not to be seen ({e})"),
    }
}

/// The repository's root.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const FUNCTIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/behaviors/executors");

/// A reference executor: today's, in `examples/`, or release 0.5's, byte for byte as its tag has
/// it, which proves that an executor written for 0.5 still works (TMR-9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Executor {
    Bash,
    Python,
    BashV05,
    PythonV05,
}

/// The reference executors: the feature runs once with each.
pub const EXECUTORS: [Executor; 4] = [
    Executor::Bash,
    Executor::Python,
    Executor::BashV05,
    Executor::PythonV05,
];

fn tagged(scenario: &Scenario, tag: &str) -> bool {
    scenario.tags.iter().any(|t| t == tag)
}

impl Executor {
    /// The executor, and the file of `function`'s code that it performs.
    fn files(self, function: &str) -> (PathBuf, PathBuf) {
        let (executor, extension) = match self {
            Self::Bash => ("examples/executor.sh", "sh"),
            Self::Python => ("examples/executor.py", "py"),
            Self::BashV05 => ("ci/fixtures/executors-v0.5/executor.sh", "sh"),
            Self::PythonV05 => ("ci/fixtures/executors-v0.5/executor.py", "py"),
        };
        (
            Path::new(ROOT).join(executor),
            Path::new(FUNCTIONS).join(format!("{function}.{extension}")),
        )
    }

    /// The scenario written for this executor's release that it leaves out here, and why.
    fn left_out(self) -> Option<(&'static str, &'static str)> {
        (self == Self::BashV05 && cfg!(target_os = "macos")).then_some((
            "XTR-007",
            "on macOS a stop can end release 0.5's executor.sh with SIGHUP before it gives its run \
             back, which #69 and #80 fixed in today's and its copy must keep",
        ))
    }

    /// Whether this executor performs `scenario`: a 0.5 one, those of the releases it knew.
    pub fn performs(self, scenario: &Scenario) -> bool {
        match self {
            Self::Bash | Self::Python => true,
            Self::BashV05 | Self::PythonV05 => {
                (tagged(scenario, "release-0.4") || tagged(scenario, "release-0.5"))
                    && !self.left_out().is_some_and(|(id, _)| tagged(scenario, id))
            }
        }
    }

    /// How many scenarios run with this executor, written here so that none goes unnoticed.
    pub fn runs(self) -> usize {
        match self {
            Self::Bash | Self::Python => 9,
            Self::PythonV05 => 6,
            Self::BashV05 if cfg!(target_os = "macos") => 5,
            Self::BashV05 => 6,
        }
    }
}

#[derive(World)]
#[world(init = Self::new)]
pub struct Executors {
    executor: Executor,
    // Before `dir`, which holds the data directory.
    served: Option<Listed>,
    /// The engines that `serve` sent SIGKILL (XTR-003), for the teardown to search and reap.
    killed: Vec<Listed>,
    /// The client of the served engine, one for all its calls, which so share a connection. With
    /// one each, XTR-002 opened about 600 while it waited for its run, and macOS keeps the port of
    /// a closed one for 30 seconds (#89). No call here is sent again, but for what hyper does by
    /// itself: it sends a request again if the connection had closed before the request was sent.
    client: Option<Client>,
    executors: Vec<Group>,
    dir: TempDir,
    admin: String,
    execute: String,
    /// What "pay" does besides writing its line: `XTR_PAY`.
    pay: &'static str,
    /// The function the executors claim, and the file of its code.
    function: String,
    file: &'static str,
    /// The lease the executors ask for; none is the engine's 60 seconds.
    lease_seconds: Option<u32>,
    run: Option<String>,
    /// When the last `When` ended, which a `Then`'s seconds count from.
    since: Instant,
    audit: Audit,
    /// The scenario, open to the run's watchdog until the World is dropped.
    begun: Option<Begun>,
}

impl fmt::Debug for Executors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Executors")
            .field("executor", &self.executor)
            .field("pay", &self.pay)
            .field("run", &self.run)
            .finish_non_exhaustive()
    }
}

impl Executors {
    fn new() -> Self {
        Self {
            executor: Executor::Bash,
            served: None,
            killed: Vec::new(),
            client: None,
            executors: Vec::new(),
            dir: tempfile::tempdir().unwrap(),
            admin: String::new(),
            execute: String::new(),
            pay: "",
            function: "order".into(),
            file: "order",
            lease_seconds: None,
            run: None,
            since: Instant::now(),
            audit: Audit::default(),
            begun: None,
        }
    }

    fn begun(&self) -> &Begun {
        self.begun.as_ref().expect("a scenario that has begun")
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn url(&self) -> String {
        self.served.as_ref().expect("a served engine").url()
    }

    fn client(&self) -> &Client {
        self.client.as_ref().expect("a served engine")
    }

    fn admin(&self) -> Call {
        Call::with_key(Secret::new(self.admin.clone()))
    }

    fn log(&self, n: usize) -> String {
        std::fs::read_to_string(self.dir.path().join(format!("executor-{n}.log"))).unwrap()
    }

    /// Each executor, whether it still runs, and its log, searched for keys first: what a wait
    /// that ran out has to show for it (#75).
    fn executor_report(&self) -> String {
        let mut text = String::new();
        for (n, group) in self.executors.iter().enumerate() {
            let state = state(group.pid());
            let log = self.log(n);
            self.audit.check(log.as_bytes(), "executor output");
            text.push_str(&format!("\nexecutor {n}, {state}:\n{log}"));
        }
        text
    }

    /// The answer to the call `what`. One that fails says what its error does not (#89): how long
    /// it took, whether another scenario held the thread, and what the engine did meanwhile. Its
    /// error names the system's error under it, if there is one (README).
    async fn call<T>(&self, what: &str, call: impl Future<Output = Result<T, OpError>>) -> T {
        let (answer, took, held) = timed(call).await;
        let e = match answer {
            Ok(answer) => return answer,
            Err(e) => e,
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        self.audit.op_error(&e);
        panic!(
            "{what} failed after {took:?}, at {} ms since 1970, and its task once went {held:?} \
             without running: {e:?}{}",
            now.as_millis(),
            self.engine_report()
        )
    }

    /// Whether the engine runs, and the end of its log, searched for keys first.
    fn engine_report(&self) -> String {
        let Some(served) = &self.served else {
            return "\nno engine is served".to_owned();
        };
        self.report(served)
    }

    /// Whether `served`, the engine or one that `serve` killed, runs, and the end of its log,
    /// searched for keys first.
    fn report(&self, served: &Served) -> String {
        let log = served.log();
        self.audit.diagnostics(log.as_bytes(), "serve stderr");
        let lines: Vec<_> = log.lines().collect();
        let end = lines[lines.len().saturating_sub(40)..].join("\n");
        format!(
            "\nthe engine, {}, its log ends:\n{end}",
            state(served.pid())
        )
    }

    /// The lines the function wrote.
    fn lines(&self) -> Vec<String> {
        self.written_to("lines")
    }

    /// The process IDs of the children that step "work" started.
    fn children(&self) -> Vec<Pid> {
        let children = self.written_to("children");
        let pid = |line: &String| Pid::from_raw(line.parse().unwrap()).unwrap();
        children.iter().map(pid).collect()
    }

    fn written_to(&self, file: &str) -> Vec<String> {
        match std::fs::read_to_string(self.dir.path().join(file)) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => panic!("{e}"),
        }
    }

    fn count(&self, name: &str) -> usize {
        self.lines().iter().filter(|line| *line == name).count()
    }

    /// Starts one more executor, logging to `executor-<n>.log`, on the starter thread (`start`).
    /// That thread puts it on the watchdog's list, with the watchdog's gate held from before the
    /// start (`Lister::start`), and gives it to its guard, `Group`.
    async fn spawn(&mut self) {
        let (executor, function) = self.executor.files(self.file);
        let n = self.executors.len();
        let log = self.dir.path().join(format!("executor-{n}.log"));
        let binary = command();
        let bin_dir = Path::new(binary.get_program()).parent().unwrap().to_owned();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin_dir];
        paths.extend(std::env::split_paths(&path));
        let mut cmd = Command::new(executor);
        cmd.arg(format!("{}@v1", self.function)).arg(function);
        cmd.args(self.lease_seconds.map(|seconds| seconds.to_string()));
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("IRONFLOWX_") {
                cmd.env_remove(name);
            }
        }
        cmd.env("PATH", std::env::join_paths(paths).unwrap())
            .env("IRONFLOWX_URL", self.url())
            .env("IRONFLOWX_KEY", &self.execute)
            .env("XTR_DIR", self.dir.path())
            .env("XTR_PAY", self.pay)
            // Teardown's SIGKILL leaves the bash executor's scratch directory here.
            .env("TMPDIR", self.dir.path())
            .own_group()
            .stdin(Io::Null);
        let (lister, ended) = (self.begun().lister(), self.begun().reaper());
        let group = start::started(move || {
            let log = File::create(log).unwrap();
            cmd.stdout(log.try_clone().unwrap()).stderr(log);
            let start = || Group::new(start::spawn(&mut cmd).unwrap(), ended);
            lister.start(start, |group| Started::Group(group.pid()))
        })
        .await;
        self.executors.push(group);
    }

    async fn put(&self, max_attempts: Option<u32>) {
        self.put_with(max_attempts, None).await;
    }

    async fn put_with(&self, max_attempts: Option<u32>, step_timeout_seconds: Option<u32>) {
        let request = PutFunctionRequest {
            name: self.function.clone(),
            code: "v1".into(),
            triggers: vec![format!("{}.placed", self.function)],
            max_attempts,
            first_delay_seconds: None,
            max_delay_seconds: None,
            run_timeout_seconds: None,
            step_timeout_seconds,
        };
        let (client, admin) = (self.client(), self.admin());
        self.call("PutFunction", client.put_function(&admin, request))
            .await;
    }

    fn go(&self) {
        std::fs::write(self.dir.path().join("go"), "").unwrap();
    }

    /// Waits until the function has written `name` `count` times.
    async fn written(&self, name: &str, count: usize) {
        let what = format!("{count} {name:?}");
        let written = || (self.count(name) >= count).then_some(());
        until_seen(&what, || self.executor_report(), written).await;
    }

    async fn journal(&self) -> Vec<JournalEntry> {
        let run_id = self.run.clone().expect("a run");
        let request = GetRunJournalRequest {
            run_id,
            ..Default::default()
        };
        let (client, admin) = (self.client(), self.admin());
        let journal = client.get_run_journal(&admin, request);
        self.call("GetRunJournal", journal).await.entries
    }

    async fn get_run(&self) -> Run {
        let run_id = self.run.clone().expect("a run");
        let request = GetRunRequest {
            run_id,
            ..GetRunRequest::default()
        };
        let (client, admin) = (self.client(), self.admin());
        self.call("GetRun", client.get_run(&admin, request)).await
    }

    /// The run, once it has ended.
    async fn ended(&self) -> Run {
        let started = Instant::now();
        loop {
            let run = self.get_run().await;
            if matches!(run.status, RunStatus::Completed | RunStatus::Failed) {
                return run;
            }
            assert!(
                started.elapsed() < LATE,
                "the run did not end: {run:?}{}",
                self.executor_report()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn completed(&self) -> Run {
        let run = self.ended().await;
        assert_eq!(run.status, RunStatus::Completed, "{run:?}");
        run
    }

    async fn failed(&self) -> ironflowx_proto::RunError {
        let run = self.ended().await;
        assert_eq!(run.status, RunStatus::Failed, "{run:?}");
        run.error.expect("a failed run's error")
    }

    /// Kills the executors. Then, on a thread of its own, reaps the executors, searches the output
    /// of the engines that `serve` killed for keys and reaps them, and stops the engine. The waits
    /// are off the thread every scenario runs on: a stop that takes its time must not hold another
    /// scenario's next poll. A teardown that outlasts its bound (`TEARDOWN`, and the reaps) fails
    /// the scenario, which names it and what it waited for, and what it had not come to reap is
    /// killed.
    async fn finish(&mut self) {
        let executors = std::mem::take(&mut self.executors);
        let (killed, served) = (std::mem::take(&mut self.killed), self.served.take());
        // Each executor's `end`, the drop of each killed engine and the drop of each engine's
        // `Sleep` waits for its reap.
        let reaps = |count: usize, reap: Duration| {
            reap.saturating_mul(u32::try_from(count).unwrap_or(u32::MAX))
        };
        let engines = killed.len() + usize::from(served.is_some());
        let bound = TEARDOWN
            .saturating_add(reaps(executors.len(), REAP))
            .saturating_add(reaps(killed.len(), start::REAP))
            .saturating_add(reaps(engines, watchdog::DROPPED));
        let audit = std::mem::take(&mut self.audit);
        let (dir, data_dir) = (self.dir.path().to_owned(), self.data_dir());
        let what = format!(
            "the teardown, of {} executors, {} killed engines and {}",
            executors.len(),
            killed.len(),
            if served.is_some() {
                "the engine"
            } else {
                "no engine"
            }
        );
        // None is reaped yet, so each ID is still its group's.
        for group in &executors {
            let _ = kill_process_group(group.pid(), Signal::KILL);
        }
        // Each is the watchdog's, and this scenario's, to kill until the teardown comes to reap it.
        let teardown = move || {
            for (n, mut group) in executors.into_iter().enumerate() {
                // An executor that is left fails the scenario. The drop of the others ends them.
                group.end().unwrap_or_else(|e| panic!("{e}"));
                let log = dir.join(format!("executor-{n}.log"));
                audit.check(&std::fs::read(log).unwrap(), "executor output");
            }
            // Before the drop, which reaps each, and closes its files.
            for engine in &killed {
                engine.searched(&audit);
            }
            drop(killed);
            if let Some(served) = served {
                // The stop reaps it. Each of its waits has an end, the copy of the data directory's
                // too (README), and a stop that fails kills the engine.
                // Its group stays on the list until `held` is dropped, after the stop has reaped
                // the engine: a watchdog that fires meanwhile kills the engine.
                let (engine, held) = served.taken();
                engine.stop(&data_dir, &audit);
                drop(held);
            }
        };
        if within(bound, teardown).await.is_none() {
            self.begun().kill();
            let scenario = self.begun().name();
            panic!("{scenario}: {what} did not end in {bound:?}");
        }
    }
}

/// An engine that `serve` started, in a process group of its own with a `Sleep` (`anchor`). The
/// group is on the watchdog's list from the start until the `Sleep` is dropped, which is after the
/// engine is reaped: by the drop, which kills the engine and reaps it, or by the stop of a `taken`
/// engine. So a watchdog that fires during that stop kills the engine. Until the `Sleep` is reaped,
/// the group's ID is the scenario's, so the engine may be reaped while the group is listed: in a
/// panic too, when the teardown's thread does not start and its closure is dropped, and when the
/// step whose start it was is dropped before the start ends.
struct Listed {
    engine: Option<Served>,
    held: Option<Sleep>,
}

impl std::ops::Deref for Listed {
    type Target = Served;

    fn deref(&self) -> &Served {
        self.engine.as_ref().expect("an engine")
    }
}

impl Listed {
    fn new((engine, held): (Served, Sleep)) -> Self {
        Self {
            engine: Some(engine),
            held: Some(held),
        }
    }

    /// The engine's process group, as the scenario lists it.
    fn group(&self) -> Pid {
        self.held.as_ref().expect("a sleep").group()
    }

    /// Searches the engine's entire output for keys (TEN-3), as a stop searches it: for an engine
    /// that no stop checks, such as one that `serve` killed. That one has ended, so its output is
    /// whole.
    fn searched(&self, audit: &Audit) {
        let engine = self.engine.as_ref().expect("an engine");
        engine.searched(audit, "killed engine");
    }

    /// The engine, for a stop that reaps it, and its `Sleep`, to drop after that stop. The group
    /// stays on the watchdog's list until then.
    fn taken(mut self) -> (Served, Sleep) {
        let engine = self.engine.take().expect("an engine");
        (engine, self.held.take().expect("a sleep"))
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        if let Some(mut engine) = self.engine.take() {
            engine.kill();
            // Dropping it reaps it, within `start::REAP`. Its group is still on the list.
            drop(engine);
        }
        // Then the `Sleep`'s drop kills the group, takes it off the list and reaps the `sleep`.
        drop(self.held.take());
    }
}

/// How long the drop of a `Group` waits for its executor to end after SIGKILL.
const REAP: Duration = Duration::from_secs(10);

/// An executor, in a process group of its own, on the watchdog's list from its start until it is
/// ended. `end`, or the drop of one not ended, kills the group, takes it off the list and reaps the
/// executor within `REAP`, however the scenario ends: in its teardown, in a panic, or when the step
/// whose start it was is dropped before the start ends. The kill comes first, so a watchdog that
/// fires meanwhile finds it on the list. An executor not reaped in time is killed and waited for
/// again by the next `end` or the drop. The drop writes what failed to stderr, with no panic: a
/// panic in a drop while a panic unwinds would abort the runner.
struct Group {
    child: Process,
    ended: Box<dyn Fn(Started) + Send>,
    /// Whether the executor is reaped, or its reap failed: its ID may then be another process's.
    done: bool,
}

impl Group {
    fn new(child: Process, ended: impl Fn(Started) + Send + 'static) -> Self {
        Self {
            child,
            ended: Box::new(ended),
            done: false,
        }
    }

    /// The executor, which leads its group.
    fn pid(&self) -> Pid {
        self.child.pid()
    }

    /// Kills the group, takes it off the list and reaps the executor: what failed, if anything.
    fn end(&mut self) -> Result<(), String> {
        if self.done {
            return Ok(());
        }
        let pid = self.pid();
        let raw = pid.as_raw_nonzero();
        // Not reaped yet, so the ID is still the group's. ESRCH: no process of it is left to kill.
        // EPERM on macOS: each process left in it has ended and is not reaped, as the executor is
        // after the teardown's kill. An executor that does not end is found by the reap below.
        let killed = match kill_process_group(pid, Signal::KILL) {
            Ok(()) | Err(Errno::SRCH | Errno::PERM) => Ok(()),
            Err(e) => Err(format!("the kill of executor group {raw}: {e}")),
        };
        // Before the reap: the watchdog kills no ID that may be another process's.
        (self.ended)(Started::Group(pid));
        let reap = poll(REAP, || self.child.try_wait().transpose());
        // None: not reaped, so the ID is still the group's, for the next kill.
        self.done = reap.is_some();
        let reaped = match reap {
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(format!("the reap of executor {raw}: {e}")),
            None => Err(format!(
                "executor {raw} did not end in {REAP:?} after SIGKILL"
            )),
        };
        killed.and(reaped)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Err(e) = self.end() {
            let _ = writeln!(std::io::stderr(), "{e}");
        }
    }
}

/// The state of an executor, and an executor whose start no step took, on cases made for each.
pub async fn fixtures() {
    states();
    dropped_start().await;
}

/// The fixtures that need the binary, once it is built: an engine taken for its stop.
pub fn engine_fixtures() {
    taken_engine();
}

/// How long `taken_engine` has: the wait for its engine's end after the kill (`start::REAP`), the
/// reap of the engine (`start::REAP`) and the drop of its `Sleep` (`watchdog::DROPPED`), with
/// `MARGIN` for the start.
const TAKEN: Duration = start::REAP
    .saturating_mul(2)
    .saturating_add(watchdog::DROPPED)
    .saturating_add(MARGIN);

/// An engine taken for its stop, as the teardown takes it, stays on its scenario's list until its
/// `Sleep` is dropped: a kill of what the scenario listed, as a watchdog that fires makes, kills
/// it. The group is on the list at the kill, so only that kill can be what ended the engine.
fn taken_engine() {
    let watchdog = Watchdog::start("a taken engine".into(), TAKEN);
    let begun = watchdog.scenarios().begin("taken (a.feature:1)".into());
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let (lister, ended) = (begun.lister(), begun.reaper());
    let listed = start::blocking(move || {
        let start = || Listed::new(anchor(&data_dir, "127.0.0.1:0", ended));
        lister.start(start, |engine| Started::Group(engine.group()))
    });
    let (engine, held) = listed.taken();
    let (pid, group) = (engine.pid(), held.group());
    assert_eq!(
        begun.started(),
        [Started::Group(group)],
        "a taken engine's group is on the list until its `Sleep` is dropped"
    );
    begun.kill();
    let seen = poll(start::REAP, || end(pid));
    // Before the checks: the drops reap the engine, and then the `Sleep`.
    drop(engine);
    drop(held);
    let left = begun.started();
    assert!(
        left.is_empty(),
        "the drop of the `Sleep` takes the group off the list: {left:?}"
    );
    assert_eq!(
        seen.and_then(|status| status.terminating_signal()),
        Some(Signal::KILL.as_raw()),
        "a taken engine is the watchdog's to kill: {seen:?}"
    );
}

/// A start of an executor whose future is dropped while the starter runs it: what it started is
/// killed with its group, and reaped. Cucumber drops no step's future, but the start must not rely
/// on that.
async fn dropped_start() {
    let watchdog = Watchdog::start("a dropped start".into(), Duration::from_secs(60));
    let begun = watchdog.scenarios().begin("dropped (a.feature:1)".into());
    let (lister, ended) = (begun.lister(), begun.reaper());
    let (dropped, gone) = std::sync::mpsc::channel::<()>();
    let (pid_of, spawned) = std::sync::mpsc::channel::<Pid>();
    let mut sleep = Command::new("sleep");
    sleep.arg("600").own_group();
    let mut start = Box::pin(start::started(move || {
        gone.recv_timeout(Duration::from_secs(30))
            .expect("the drop");
        let start = || Group::new(start::spawn(&mut sleep).unwrap(), ended);
        let group = lister.start(start, |group| Started::Group(group.pid()));
        pid_of.send(group.pid()).unwrap();
        group
    }));
    // Polled once, which asks for the start, and then dropped.
    tokio::select! {
        biased;
        _ = &mut start => unreachable!("the start waits for the drop"),
        () = std::future::ready(()) => {}
    }
    drop(start);
    dropped.send(()).unwrap();
    let pid = spawned.recv_timeout(Duration::from_secs(30));
    // The starter runs one job at a time, and the job before this one drops what it started. This
    // waits for that drop even when the start is late, so no panic ends the run before it. The
    // watchdog bounds the wait: it kills what is listed and exits.
    start::started(|| ()).await;
    let pid = pid.expect("the start");
    let left = waitid(WaitId::Pid(pid), SEEN);
    if left.is_ok() {
        let _ = kill_process_group(pid, Signal::KILL);
    }
    assert_eq!(
        left.err(),
        Some(Errno::CHILD),
        "what a start that no step took started is killed and reaped"
    );
}

/// The state of an executor, on processes made for it.
fn states() {
    let spawn = |mut command: Command| start::blocking(move || start::spawn(&mut command).unwrap());
    let mut sleep = Command::new("sleep");
    sleep.arg("600");
    let mut child = spawn(sleep);
    let pid = child.pid();
    let late = Duration::from_secs(10);
    assert_eq!(state(pid), "running");
    kill_process(pid, Signal::STOP).unwrap();
    let stopped = poll(late, || (state(pid) == "stopped").then_some(()));
    assert!(stopped.is_some(), "{}", state(pid));
    kill_process(pid, Signal::KILL).unwrap();
    let killed = poll(late, || (state(pid) == "ended by signal 9").then_some(()));
    assert!(killed.is_some(), "{}", state(pid));
    // Seen, and not reaped.
    assert_eq!(state(pid), "ended by signal 9");
    child.wait().unwrap();
    let mut sh = Command::new("sh");
    sh.args(["-c", "exit 3"]);
    let mut child = spawn(sh);
    let pid = child.pid();
    let exited = poll(late, || (state(pid) == "exited with 3").then_some(()));
    assert!(exited.is_some(), "{}", state(pid));
    child.wait().unwrap();
}

async fn until<T>(what: &str, f: impl FnMut() -> Option<T>) -> T {
    until_seen(what, String::new, f).await
}

/// What `f` gives, asked until it gives it. After `LATE` the wait fails as `what`, with what
/// `seen` has to show for it.
async fn until_seen<T>(
    what: &str,
    seen: impl Fn() -> String,
    mut f: impl FnMut() -> Option<T>,
) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = f() {
            return value;
        }
        assert!(started.elapsed() < LATE, "not {what} in time{}", seen());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Serves the scenario's data directory, in place of the engine it had, if any, which it kills
/// first. Each engine starts on the starter thread (`start`), and is waited for between the polls
/// of the others: its start is awaited, and each probe of it, which may wait for an answer, is on
/// a thread of its own. The killed engine's end is seen with no reap, which would hold the others
/// until the system had ended the engine. The teardown reaps it on its own thread.
async fn serve(w: &mut Executors, listen: String) {
    if let Some(engine) = w.served.take() {
        let pid = engine.pid();
        // Not reaped, so the ID is still the engine's, and the watchdog's to kill until the
        // teardown comes to reap it.
        let _ = kill_process(pid, Signal::KILL);
        w.killed.push(engine);
        let engine = w.killed.last().expect("the engine just killed");
        // An engine that has ended no longer holds the port or the data directory.
        let ended = || end(pid);
        let status = until_seen("the killed engine ended", || w.report(engine), ended).await;
        // One that ended before the signal, as by a crash, was not killed there.
        assert_eq!(
            status.terminating_signal(),
            Some(Signal::KILL.as_raw()),
            "the engine ended before its SIGKILL{}",
            w.report(engine)
        );
    }
    let (data_dir, lister, ended) = (w.data_dir(), w.begun().lister(), w.begun().reaper());
    let served = start::started(move || {
        let start = || Listed::new(anchor(&data_dir, &listen, ended));
        lister.start(start, |engine| Started::Group(engine.group()))
    })
    .await;
    let pid = served.pid();
    w.served = Some(served);
    let listening = || {
        alive(w, pid, "listen");
        w.served.as_ref().expect("a served engine").listens()
    };
    let url = until("the engine listening", listening).await;
    w.client = Some(client(&url));
    let started = Instant::now();
    loop {
        let probed = url.clone();
        if within(LATE, move || ready_at(&probed)).await == Some(true) {
            return;
        }
        alive(w, pid, "be ready");
        assert!(started.elapsed() < LATE, "the engine not ready in time");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Fails the step at once if the engine `pid` has ended while the step waited for it to `what`, as
/// one that finds its port taken does, with how it ended.
fn alive(w: &Executors, pid: Pid, what: &str) {
    assert!(
        end(pid).is_none(),
        "the engine ended while the step waited for it to {what}{}",
        w.engine_report()
    );
}

#[given("the engine is served on a fresh data directory")]
async fn served(w: &mut Executors) {
    serve(w, "127.0.0.1:0".into()).await;
    w.admin = admin_key(&w.data_dir());
    w.audit.file_key(&w.admin);
}

#[given(
    regex = r#"^a function that performs steps "reserve", "pay" and "notify", each writing a line to a file$"#
)]
async fn function(w: &mut Executors) {
    w.put(None).await;
}

#[given(regex = r#"^a reference executor with a key that holds only "execute"$"#)]
async fn execute_key(w: &mut Executors) {
    let request = CreateKeyRequest {
        scopes: [Scope::Execute].into(),
        expires_at: None,
        label: None,
        if_label_absent: false,
    };
    let (client, admin) = (w.client(), w.admin());
    let created = w
        .call("CreateKey", client.create_key(&admin, request))
        .await;
    w.execute = created.key.expose().to_owned();
    w.audit.remember(&w.execute);
}

/// A function that waits in "pay" is running: an executor took its run.
#[given(regex = r#"^the function waits in "pay"(?: after writing its line)?$"#)]
async fn waits(w: &mut Executors) {
    w.pay = "wait";
    w.spawn().await;
    start(w).await;
}

#[given(regex = r#"^"pay" always fails and the function has 2 attempts$"#)]
async fn always_fails(w: &mut Executors) {
    w.pay = "fail";
    w.put(Some(2)).await;
}

#[given(regex = r#"^"pay" returns more than 512 KiB$"#)]
fn large(w: &mut Executors) {
    w.pay = "large";
}

/// Neither function handles a step's failure.
#[given(regex = r#"^the code does not handle the failure of "pay"$"#)]
fn unhandled(_: &mut Executors) {}

#[when("a client emits the event that triggers it")]
async fn emit(w: &mut Executors) {
    w.spawn().await;
    let request = EmitRequest {
        name: "order.placed".into(),
        data: Some(br#"{"id": 7}"#.to_vec()),
        content_type: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    let (client, admin) = (w.client(), w.admin());
    let emitted = w.call("Emit", client.emit(&admin, request)).await;
    let request = ListRunsRequest {
        event_id: Some(emitted.event_id.to_string()),
        ..ListRunsRequest::default()
    };
    let page = w.call("ListRuns", client.list_runs(&admin, request)).await;
    let [run] = &page.runs[..] else {
        panic!("one run: {page:?}")
    };
    w.run = Some(run.run_id.to_string());
}

async fn start(w: &mut Executors) {
    let request = StartRunRequest {
        function: w.function.clone(),
        input: Some(br#"{"id": 7}"#.to_vec()),
        idempotency_key: None,
    };
    let (client, admin) = (w.client(), w.admin());
    let started = w.call("StartRun", client.start_run(&admin, request)).await;
    w.run = Some(started.run_id.to_string());
}

#[when("the function is started")]
async fn started(w: &mut Executors) {
    w.spawn().await;
    start(w).await;
}

#[when("the executor's process is killed there with SIGKILL and another one starts")]
async fn killed(w: &mut Executors) {
    w.written("pay", 1).await;
    // The executor alone: what it started must stop calling the engine without it.
    let pid = w.executors[0].pid();
    kill_process(pid, Signal::KILL).unwrap();
    until("killed", || {
        let status = waitid(WaitId::Pid(pid), SEEN).unwrap();
        status.filter(WaitIdStatus::killed)
    })
    .await;
    w.go();
    w.spawn().await;
}

#[when("the engine is killed there with SIGKILL and served again, and the function is let go")]
async fn engine_killed(w: &mut Executors) {
    w.written("pay", 1).await;
    let url = w.url();
    let listen = url.strip_prefix("http://").expect("an http URL").to_owned();
    serve(w, listen).await;
    w.go();
}

#[when("the executor is sent SIGTERM and another one starts")]
async fn terminated(w: &mut Executors) {
    w.written("pay", 1).await;
    let pid = w.executors[0].pid();
    kill_process(pid, Signal::TERM).unwrap();
    // An end only: on macOS `waitid` gives a stopped child too (`end`).
    let ended = || end(pid);
    until_seen("the executor ended", || w.executor_report(), ended).await;
    let log = w.log(0);
    w.audit.check(log.as_bytes(), "executor output");
    assert_eq!(state(pid), "exited with 0", "{log}");
    assert!(log.contains("executor: released"), "{log}");
    w.go();
    w.spawn().await;
}

#[then("the run completes with the function's output")]
async fn completes_with_output(w: &mut Executors) {
    let run = w.completed().await;
    let output: Value = serde_json::from_slice(&run.output.unwrap()).unwrap();
    assert_eq!(output, json!({"id": 7, "done": true}));
}

#[then("the run completes")]
async fn completes(w: &mut Executors) {
    w.completed().await;
}

#[then("the run completes, with no lost lease")]
async fn completes_released(w: &mut Executors) {
    w.completed().await;
    let entries = w.journal().await;
    let kinds: Vec<_> = entries.iter().map(|e| &e.kind).collect();
    assert!(
        kinds
            .iter()
            .any(|kind| matches!(kind, JournalKind::Released { .. })),
        "{kinds:?}"
    );
    assert!(
        !kinds.iter().any(|kind| matches!(
            kind,
            JournalKind::Claimed {
                lost_leases: Some(_),
                ..
            }
        )),
        "{kinds:?}"
    );
}

#[then(regex = r#"^the run fails with the error of "pay"$"#)]
async fn fails_with_pay(w: &mut Executors) {
    let error = w.failed().await;
    assert_eq!(error.code, None);
    assert_eq!(error.message, "pay failed");
    let step = error.step.expect("a step");
    assert_eq!((step.position, step.name.as_str()), (2, "pay"));
}

#[then("the run fails with an error that names the limit")]
async fn fails_at_limit(w: &mut Executors) {
    let error = w.failed().await;
    assert!(error.message.contains("524288"), "{error:?}");
}

/// Waits until `seen` holds of the run, `seconds` after the last `When` at the latest.
async fn run_within(w: &Executors, seconds: u64, what: &str, seen: impl Fn(&Run) -> bool) -> Run {
    loop {
        // Before the read, so that a read that took its time is not counted as late.
        let asked = w.since.elapsed();
        let run = w.get_run().await;
        assert!(
            asked <= Duration::from_secs(seconds),
            "not {what} within {seconds} seconds: {run:?}{}",
            w.executor_report()
        );
        if seen(&run) {
            return run;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Whether the process `pid`, not this one's child, has ended and been reaped.
fn ended(pid: Pid) -> bool {
    test_kill_process(pid).is_err()
}

#[given(
    regex = r#"^function "(remind)" whose code performs step "load", sleeps 10 seconds in step "nap", then performs step "send", appending each step it performs to a file$"#
)]
async fn remind(w: &mut Executors, name: String) {
    w.function = name;
    w.file = "remind";
    w.put(None).await;
}

#[given(
    regex = r#"^function "(\w+)"(?: with step_timeout_seconds (\d+) and max_attempts (\d+),)? whose step "work" starts a child that sleeps 60 seconds$"#
)]
async fn starts_a_child(w: &mut Executors, name: String, timeout: String, attempts: String) {
    w.function = name;
    w.file = "child";
    w.put_with(attempts.parse().ok(), timeout.parse().ok())
        .await;
}

#[given(regex = r#"^a reference executor of "(\w+)@v1"(?: with a (\d+) second lease)? runs$"#)]
async fn executor_runs(w: &mut Executors, name: String, lease: String) {
    assert_eq!(name, w.function);
    w.lease_seconds = lease.parse().ok();
    w.spawn().await;
    let claiming = || w.log(0).contains("executor: claiming").then_some(());
    until_seen("claiming", || w.executor_report(), claiming).await;
}

#[given(
    regex = r#"^a reference executor of "(\w+)@v1" with a (\d+) second lease waits in step "work" of a run$"#
)]
async fn waits_in_work(w: &mut Executors, name: String, lease: String) {
    executor_runs(w, name, lease).await;
    start(w).await;
    let child = || w.children().first().copied();
    until_seen("a child of \"work\"", || w.executor_report(), child).await;
}

#[when(regex = r#"^a run of "(\w+)" is started$"#)]
async fn a_run_is_started(w: &mut Executors, name: String) {
    assert_eq!(name, w.function);
    start(w).await;
    w.since = Instant::now();
}

#[when(regex = r#"^the operator relabels the run to "(\w+)"$"#)]
async fn relabelled(w: &mut Executors, code: String) {
    let request = RelabelRunRequest {
        run_id: w.run.clone().expect("a run"),
        code,
        if_unheld: false,
    };
    let (client, admin) = (w.client(), w.admin());
    w.call("RelabelRun", client.relabel_run(&admin, request))
        .await;
    w.since = Instant::now();
}

#[then(
    regex = r#"^within (\d+) seconds the run reads queued with no lease, and the file shows "(\w+)"$"#
)]
async fn reads_asleep(w: &mut Executors, seconds: u64, line: String) {
    // A run that no executor has claimed yet reads queued too.
    let asleep = |run: &Run| run.status == RunStatus::Queued && run.execution == 1;
    let run = run_within(w, seconds, "asleep", asleep).await;
    assert_eq!(run.lease_until, None, "{run:?}");
    assert_eq!(run.step.as_deref(), Some("nap"), "{run:?}");
    assert_eq!(w.lines(), [line]);
}

#[then(
    regex = r#"^within (\d+) seconds the run completes, and the file shows "(\w+)" once and "(\w+)" once$"#
)]
async fn completes_within(w: &mut Executors, seconds: u64, first: String, second: String) {
    let run = run_within(w, seconds, "completed", |run| run.ended_at.is_some()).await;
    assert_eq!(run.status, RunStatus::Completed, "{run:?}");
    assert_eq!(w.lines(), [first, second]);
}

#[then(
    regex = r#"^within (\d+) seconds the run reads failed with "([\w.]+)" after (\d+) attempts$"#
)]
async fn fails_within(w: &mut Executors, seconds: u64, code: String, attempts: usize) {
    let run = run_within(w, seconds, "failed", |run| run.ended_at.is_some()).await;
    assert_eq!(run.status, RunStatus::Failed, "{run:?}");
    let error = run.error.expect("a failed run's error");
    assert_eq!(error.code, Some(code), "{error:?}");
    let failures = w.journal().await;
    let failures = failures
        .iter()
        .filter(|e| matches!(e.kind, JournalKind::StepFailed { .. }));
    assert_eq!(failures.count(), attempts);
    assert_eq!(w.children().len(), attempts);
}

/// The executor ended each at the step's timeout: the log says so before it says that the engine
/// recorded the timeout, which on a new engine comes a lease's length after its open.
#[then("no child of the executor is left")]
async fn no_child_left(w: &mut Executors) {
    let children = w.children();
    let left = || children.iter().all(|&pid| ended(pid)).then_some(());
    until_seen("rid of every child", || w.executor_report(), left).await;
    let log = w.log(0);
    let mut events: Vec<_> = log
        .lines()
        .filter_map(|line| {
            ["timeout", "conflict"]
                .into_iter()
                .find(|e| line.contains(e))
        })
        .collect();
    // Two heartbeats at once, the turn's and the timer's, may each be told of one conflict.
    events.dedup();
    assert_eq!(
        events,
        ["timeout", "conflict", "timeout", "conflict"],
        "{log}"
    );
}

#[then(regex = r"^within (\d+) seconds the child has ended and the executor logs a conflict$")]
async fn child_ended_within(w: &mut Executors, seconds: u64) {
    let [child] = w.children()[..] else {
        panic!("one child: {:?}", w.children())
    };
    loop {
        let asked = w.since.elapsed();
        if ended(child) && w.log(0).contains("executor: conflict: ") {
            return;
        }
        assert!(
            asked <= Duration::from_secs(seconds),
            "no end of the child and no conflict within {seconds} seconds{}",
            w.executor_report()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// `"a", "b" and "c", once each`, `"a" once, "b" twice and no "c"`: each name with the count after
/// it, or `no` before it; unnamed lines are not counted.
#[then(regex = r"^the file holds (.+)$")]
fn holds(w: &mut Executors, text: String) {
    let lines = w.lines();
    let known = ["reserve", "pay", "notify"];
    assert!(
        lines.iter().all(|l| known.contains(&l.as_str())),
        "{lines:?}"
    );
    let mut pending: Vec<String> = Vec::new();
    let mut none = false;
    let words = text.replace(',', " ");
    for word in words.split_whitespace() {
        let count = match word {
            "once" => Some(1),
            "twice" => Some(2),
            "no" => {
                none = true;
                None
            }
            "and" | "each" => None,
            quoted => {
                let name = quoted.trim_matches('"').to_owned();
                assert!(known.contains(&name.as_str()), "{quoted}");
                if std::mem::take(&mut none) {
                    assert_eq!(w.count(&name), 0, "{name}: {lines:?}");
                } else {
                    pending.push(name);
                }
                None
            }
        };
        if let Some(count) = count {
            for name in pending.drain(..) {
                assert_eq!(w.count(&name), count, "{name}: {lines:?}");
            }
        }
    }
    assert!(pending.is_empty(), "no count for {pending:?}");
}

/// Runs `executors.feature` with one executor: whether a scenario failed, and how many passed.
pub async fn run(parser: super::Unescaped, executor: Executor) -> (bool, usize) {
    let watchdog = Watchdog::start(format!("executors.feature ({executor:?})"), FEATURE);
    let scenarios = watchdog.scenarios();
    let writer = Executors::cucumber::<&str>()
        .max_concurrent_scenarios(super::adapter::BINARIES)
        .with_parser(parser)
        .before(move |feature, _, scenario, world| {
            world.executor = executor;
            let file = feature.path.as_deref().and_then(Path::file_name);
            world.begun = Some(scenarios.begin(format!(
                "{} ({}:{})",
                scenario.name,
                file.expect("a feature file").to_string_lossy(),
                scenario.position.line
            )));
            Box::pin(async {})
        })
        .after(|_, _, _, _, world| {
            Box::pin(async {
                if let Some(world) = world {
                    world.finish().await;
                }
            })
        })
        .fail_on_skipped()
        .filter_run(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../docs/behaviors/executors.feature"
            ),
            move |feature, _, scenario| {
                let taken = super::adapter::tagged(feature, scenario);
                let left_out = executor.left_out();
                if let Some((id, why)) = left_out.filter(|(id, _)| taken && tagged(scenario, id)) {
                    println!("executors.feature ({executor:?}) leaves out {id}: {why}");
                }
                taken && executor.performs(scenario)
            },
        )
        .await;
    let passed = writer.scenarios_stats().passed;
    (writer.execution_has_failed(), passed)
}
