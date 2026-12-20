//! A bound on a whole run, kept off the thread that runs its scenarios. That thread also prints
//! them, so once it blocks, the last line of the log is only the last one printed, and names no
//! scenario step that hangs (#53). A run that outlasts its bound is failed here instead, with the
//! scenarios it had begun and not finished.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::panic::resume_unwind;
use std::process::ExitStatus;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread::JoinHandle;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, kill_process_group, waitid};

use super::executors::SEEN;
use super::start::{self, Command, Process};
use super::wait::poll;

/// What a scenario started, to kill if its run is failed. Each executor and engine leads a process
/// group of its own, and each fixture's `sleep` is in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    /// The leader of a process group, and every process in it.
    Group(Pid),
}

/// Kills each of `started` with SIGKILL. One that has ended is not an error here.
fn kill(started: &[Started]) {
    for one in started {
        let Started::Group(pid) = *one;
        let _ = kill_process_group(pid, Signal::KILL);
    }
}

/// The scenarios begun and not finished, each with what it started.
type Open = Arc<Mutex<BTreeMap<String, Vec<Started>>>>;

/// Held by a start from before its first process starts until what it started is listed
/// (`Lister::start`): an executor, or an engine and its `sleep` (`anchor` in `binary.rs`). And held
/// by a watchdog that fires, from before it kills. So the watchdog kills each group that a start
/// has started, and no start lists a group after it has killed.
type Gate = Arc<Mutex<()>>;

/// How long a watchdog that fires waits for a start that holds the gate. A start is one
/// `posix_spawn`, or two for an engine and its `sleep`, and the files for their output: under load,
/// a start of the engine alone took 1.1 seconds at most (#111).
const GATE: Duration = Duration::from_secs(10);

/// Puts `process` on what `scenario` started. A scenario that has finished lists nothing: what it
/// started is killed at once, for its guard to reap.
fn list(open: &Open, scenario: &str, process: Started) {
    let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
    match open.get_mut(scenario) {
        Some(started) => started.push(process),
        None => kill(&[process]),
    }
}

/// Takes `process` off what `scenario` started, if the scenario is still open.
fn end(open: &Open, scenario: &str, process: Started) {
    let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(started) = open.get_mut(scenario) {
        started.retain(|one| *one != process);
    }
}

/// The gate, once no start holds it, or `None` after `GATE`. `busy` is called once, when the gate
/// is first found held.
fn gate_within<'a>(gate: &'a Mutex<()>, busy: &mut impl FnMut()) -> Option<MutexGuard<'a, ()>> {
    let mut told = false;
    poll(GATE, || match gate.try_lock() {
        Ok(held) => Some(held),
        Err(TryLockError::Poisoned(held)) => Some(held.into_inner()),
        Err(TryLockError::WouldBlock) => {
            if !std::mem::replace(&mut told, true) {
                busy();
            }
            None
        }
    })
}

/// A run's bound, from `start` until it is dropped.
pub struct Watchdog {
    open: Open,
    gate: Gate,
    ended: Option<Sender<()>>,
    watcher: Option<JoinHandle<()>>,
}

impl Watchdog {
    /// Watches a run, named by `what`. If it is not dropped within `bound`, it prints the
    /// scenarios still open, kills what they started and exits the process with status 1.
    pub fn start(what: String, bound: Duration) -> Self {
        Self::start_with(
            what,
            bound,
            || {},
            |report| {
                eprintln!("{report}");
                std::process::exit(1)
            },
        )
    }

    /// As `start`, but a run that outlasts its bound, or that `fire` ends, is given to `expired`,
    /// as the report of it. `busy` is called if the watchdog, fired, finds a start holding the
    /// gate.
    fn start_with(
        what: String,
        bound: Duration,
        mut busy: impl FnMut() + Send + 'static,
        expired: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        let (open, gate) = (Open::default(), Gate::default());
        let (ended, end) = mpsc::channel::<()>();
        let (watched, gated) = (open.clone(), gate.clone());
        let watcher = std::thread::spawn(move || {
            // A message is a `fire`. The drop of the watchdog ends the channel.
            if end.recv_timeout(bound) == Err(RecvTimeoutError::Disconnected) {
                return;
            }
            // Held to the end: `expired` exits the process.
            let held = gate_within(&gated, &mut busy);
            let open = watched.lock().unwrap_or_else(PoisonError::into_inner);
            let mut report = format!("{what} did not end in {bound:?}.");
            if open.is_empty() {
                report.push_str(" No scenario was open.");
            } else {
                report.push_str(" Begun and not finished:");
            }
            for (scenario, started) in open.iter() {
                report.push_str("\n  ");
                report.push_str(scenario);
                kill(started);
            }
            if held.is_none() {
                report.push_str(&format!(
                    "\nStarts held the gate for {GATE:?}: what they started may not be killed."
                ));
            }
            expired(report);
            drop(held);
        });
        Self {
            open,
            gate,
            ended: Some(ended),
            watcher: Some(watcher),
        }
    }

    /// Fires now, as if the bound had run out: for a fixture. False if the watcher has ended, as
    /// one does after its bound.
    fn fire(&self) -> bool {
        let ended = self.ended.as_ref().expect("a watcher");
        ended.send(()).is_ok()
    }

    /// Where the run's scenarios say they begin.
    pub fn scenarios(&self) -> Scenarios {
        Scenarios(self.open.clone(), self.gate.clone())
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        drop(self.ended.take());
        let _ = self.watcher.take().expect("a watcher").join();
    }
}

/// A watched run's open scenarios.
#[derive(Clone)]
pub struct Scenarios(Open, Gate);

impl Scenarios {
    /// A scenario begins: it is open until what this returns is dropped.
    pub fn begin(&self, scenario: String) -> Begun {
        let mut open = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        open.insert(scenario.clone(), Vec::new());
        Begun {
            open: self.0.clone(),
            gate: self.1.clone(),
            scenario,
        }
    }
}

/// An open scenario of a watched run.
pub struct Begun {
    open: Open,
    gate: Gate,
    scenario: String,
}

impl Begun {
    /// The scenario, as the watchdog and a wait that runs out name it.
    pub fn name(&self) -> &str {
        &self.scenario
    }

    /// What lists each group the scenario starts, for the starter thread (`start`). A group is
    /// taken off the list (`reaper`) before the process that keeps its ID is reaped, the executor
    /// or the `sleep`: then the ID may be another's.
    pub fn lister(&self) -> Lister {
        Lister {
            open: self.open.clone(),
            gate: self.gate.clone(),
            scenario: self.scenario.clone(),
        }
    }

    /// What the scenario has started and not taken off its list: for a fixture.
    pub fn started(&self) -> Vec<Started> {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.get(&self.scenario).cloned().unwrap_or_default()
    }

    /// What takes a process the scenario is about to reap off its list: not the watchdog's to kill
    /// any more. It may outlive this borrow, as a guard or a teardown's thread does.
    pub fn reaper(&self) -> impl Fn(Started) + Send + 'static {
        let (open, scenario) = (self.open.clone(), self.scenario.clone());
        move |process| end(&open, &scenario, process)
    }

    /// Kills what the scenario started and has not taken off its list, as the watchdog would: for a
    /// teardown that ran out of time. No group loses its ID meanwhile: the `reaper` waits for this
    /// to return, and the process that keeps the ID is reaped only after the `reaper`. A stop may
    /// reap an engine meanwhile, but its `sleep` keeps the ID.
    pub fn kill(&self) {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(started) = open.get(&self.scenario) {
            kill(started);
        }
    }
}

impl Drop for Begun {
    /// Closes the scenario, and kills what it left on its list, as the watchdog would. A group is
    /// left there only if its guard has not ended it yet, as when a step is dropped while the
    /// starter runs its start. The process that keeps the ID of a group on the list is not reaped,
    /// so each ID is still the group's.
    fn drop(&mut self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(started) = open.remove(&self.scenario) {
            kill(&started);
        }
    }
}

/// What lists the processes an open scenario starts (`Begun::lister`).
pub struct Lister {
    open: Open,
    gate: Gate,
    scenario: String,
}

impl Lister {
    /// What `start` returns, which has started one group, with that group listed as `started`
    /// names it. The gate is held from before the start to the listing: a watchdog that fires
    /// meanwhile waits for the listing, and then kills that group too. A watchdog that has fired
    /// holds the gate, so no start begins after it.
    pub fn start<T>(&self, start: impl FnOnce() -> T, started: impl FnOnce(&T) -> Started) -> T {
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let value = start();
        list(&self.open, &self.scenario, started(&value));
        value
    }
}

/// A bound longer than any fixture here takes: each fires its watchdog itself.
const MINUTE: Duration = Duration::from_secs(60);

/// How long a `Sleep` waits for it to end after SIGKILL.
pub const REAP: Duration = Duration::from_secs(10);

/// How long the drop of a `Sleep` may take: `REAP` for its `sleep` to end after SIGKILL, and, for
/// one that has not ended by then, `start::REAP` more in the drop of its process, which sends
/// SIGKILL again.
pub const DROPPED: Duration = REAP.saturating_add(start::REAP);

/// How long a `Sleep`'s `sleep` runs: longer than the fixtures that hold one, which their bounds
/// check (`FIXTURES` in `binary.rs`).
pub const SLEEP: Duration = Duration::from_secs(600);

/// A fixture's `sleep` of `SLEEP`, this process's child, in a process group on its scenario's
/// list. It is a guard, and only it reaps the `sleep`: it kills the group, takes it off the list,
/// and only then reaps, within `REAP`, however the fixture ends. Until the `sleep` is reaped, no
/// other group takes the group's ID, even once the group's leader is another process that was
/// reaped. A kill that fails, or a `sleep` that does not end, is written to stderr, with no panic:
/// a panic in a drop while a panic unwinds would abort the runner.
pub struct Sleep {
    child: Process,
    group: Pid,
    ended: Box<dyn Fn(Started) + Send>,
    /// Its exit status once reaped, or how the reap failed: either way its ID may then be
    /// another process's.
    reaped: Option<io::Result<ExitStatus>>,
}

impl Sleep {
    /// One that leads a group of its own, for the scenario that `ended` takes it off the list of.
    /// It must run on the starter thread.
    pub fn start(ended: impl Fn(Started) + Send + 'static) -> Self {
        let mut sleep = Command::new("sleep");
        sleep.arg(SLEEP.as_secs().to_string()).own_group();
        let child = start::spawn(&mut sleep).unwrap();
        let group = child.pid();
        Self::new(child, group, ended)
    }

    /// One in the group that `leader` leads, which holds `stderr` open, for the scenario that
    /// `ended` takes the group off the list of. It must run on the starter thread.
    pub fn join(leader: Pid, stderr: File, ended: impl Fn(Started) + Send + 'static) -> Self {
        let mut sleep = Command::new("sleep");
        sleep
            .arg(SLEEP.as_secs().to_string())
            .join_group(leader)
            .stderr(stderr);
        let child = start::spawn(&mut sleep).unwrap();
        Self::new(child, leader, ended)
    }

    fn new(child: Process, group: Pid, ended: impl Fn(Started) + Send + 'static) -> Self {
        Self {
            child,
            group,
            ended: Box::new(ended),
            reaped: None,
        }
    }

    /// The group it is in, as its scenario lists it.
    pub fn group(&self) -> Pid {
        self.group
    }

    /// Whether the `sleep` is seen to have ended, and is not reaped: `None` if `waitid` fails. On
    /// macOS `waitid` gives a stopped child too, which is no end.
    fn seen_ended(&self) -> Option<bool> {
        let pid = self.child.pid();
        let seen = waitid(WaitId::Pid(pid), SEEN).ok()?;
        Some(seen.is_some_and(|status| status.exited() || status.killed() || status.dumped()))
    }

    /// Whether it runs: no end of it is seen, and none is reaped.
    pub fn runs(&self) -> bool {
        self.reaped.is_none() && self.seen_ended() == Some(false)
    }

    /// The signal that ended the `sleep`, if it ends within `REAP`. Only once it has ended is the
    /// group killed, taken off the list and the `sleep` reaped, as the drop does. One that runs on
    /// is left on the list, for the drop.
    pub fn reaped(&mut self) -> Option<i32> {
        if self.reaped.is_none() {
            // Seen, and not reaped: the ID is still the group's.
            poll(REAP, || (self.seen_ended() == Some(true)).then_some(()))?;
            let _ = kill_process_group(self.group, Signal::KILL);
            (self.ended)(Started::Group(self.group));
            self.reaped = Some(self.child.wait());
        }
        match &self.reaped {
            Some(Ok(status)) => status.signal(),
            _ => None,
        }
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if self.reaped.is_some() {
            return;
        }
        let raw = self.group.as_raw_nonzero();
        // The `sleep` is not reaped, so the ID is still the group's. EPERM on macOS: each process
        // left in the group has ended and is not reaped.
        match kill_process_group(self.group, Signal::KILL) {
            Ok(()) | Err(Errno::SRCH | Errno::PERM) => {}
            Err(e) => {
                let _ = writeln!(io::stderr(), "the kill of a fixture's group, {raw}: {e}");
            }
        }
        (self.ended)(Started::Group(self.group));
        let reaped = poll(REAP, || self.child.try_wait().transpose());
        if !matches!(reaped, Some(Ok(_))) {
            let line = format!("a fixture's sleep in {raw} was not reaped in {REAP:?}: {reaped:?}");
            let _ = writeln!(io::stderr(), "{line}");
        }
    }
}

/// A `Sleep` that leads a group of its own, started for `lister`'s scenario and listed. `ended`
/// takes it off the list.
fn sleep(lister: Lister, ended: impl Fn(Started) + Send + 'static) -> Sleep {
    start::blocking(move || {
        let start = || Sleep::start(ended);
        lister.start(start, |sleep| Started::Group(sleep.group()))
    })
}

/// The watchdog on runs made for it: one that ends in time, one whose bound runs out, one fired
/// with a process on its list, one fired while a start is under way, a scenario that kills what it
/// started, one that finishes with a process still on its list, and a guard that is dropped.
pub fn fixtures() {
    let (fired, fires) = mpsc::channel::<String>();
    let report = fired.clone();
    let quick = Watchdog::start_with(
        "a quick run".into(),
        MINUTE,
        || {},
        move |text| {
            report.send(text).unwrap();
        },
    );
    drop(quick.scenarios().begin("begun (a.feature:1)".into()));
    drop(quick);
    assert!(fires.try_recv().is_err(), "a run that ended was failed");

    // With no `fire`: the bound itself runs out. No scenario begins, so the report is the same
    // however late this thread is.
    let (expired, expires) = mpsc::channel::<String>();
    let short = Watchdog::start_with(
        "a short run".into(),
        Duration::from_millis(50),
        || {},
        move |text| expired.send(text).unwrap(),
    );
    let report = expires.recv_timeout(Duration::from_secs(30));
    drop(short);
    assert_eq!(
        report.as_deref(),
        Ok("a short run did not end in 50ms. No scenario was open."),
        "the report of a run whose bound ran out"
    );

    let slow = Watchdog::start_with(
        "a slow run".into(),
        MINUTE,
        || {},
        move |text| {
            fired.send(text).unwrap();
        },
    );
    let scenarios = slow.scenarios();
    drop(scenarios.begin("finished (a.feature:1)".into()));
    let open = scenarios.begin("open (a.feature:2)".into());
    let mut child = sleep(open.lister(), open.reaper());
    let fired = slow.fire();
    let report = fires.recv_timeout(Duration::from_secs(30));
    let signal = child.reaped();
    assert!(fired, "the watcher waits");
    assert_eq!(
        report.as_deref(),
        Ok("a slow run did not end in 60s. Begun and not finished:\n  open (a.feature:2)"),
        "the report of a run that outlasts its bound"
    );
    assert_eq!(
        signal,
        Some(Signal::KILL.as_raw()),
        "what an open scenario started is killed"
    );
    drop(child);
    drop(open);
    drop(slow);

    fired_mid_start();
    own_kill();
    finished();
    dropped();
}

/// A scenario's own kill takes what it started, and not what it has said ended.
fn own_kill() {
    let run = Watchdog::start_with("a run".into(), MINUTE, || {}, |_| {});
    let open = run.scenarios().begin("open (a.feature:3)".into());
    let kept = sleep(open.lister(), open.reaper());
    let mut left = sleep(open.lister(), open.reaper());
    let (kept_group, ended) = (kept.group(), open.reaper());
    std::thread::spawn(move || ended(Started::Group(kept_group)))
        .join()
        .unwrap();
    assert_eq!(
        open.started(),
        [Started::Group(left.group())],
        "what it said ended is off the list"
    );
    open.kill();
    assert_eq!(
        left.reaped(),
        Some(Signal::KILL.as_raw()),
        "what a scenario started is killed by it"
    );
    assert!(kept.runs(), "what it said ended is not killed");
}

/// A scenario that finishes kills what it left on its list, and what a start of it lists after.
fn finished() {
    let run = Watchdog::start_with("a run".into(), MINUTE, || {}, |_| {});
    let open = run.scenarios().begin("finished (a.feature:5)".into());
    let (lister, ended) = (open.lister(), open.reaper());
    let mut left = sleep(open.lister(), open.reaper());
    drop(open);
    let mut late = sleep(lister, ended);
    assert_eq!(
        left.reaped(),
        Some(Signal::KILL.as_raw()),
        "what a finished scenario left on its list is killed"
    );
    assert_eq!(
        late.reaped(),
        Some(Signal::KILL.as_raw()),
        "what a start lists after its scenario finished is killed"
    );
}

/// A dropped `Sleep` takes its group off the list, and reaps the `sleep`.
fn dropped() {
    let run = Watchdog::start_with("a run".into(), MINUTE, || {}, |_| {});
    let open = run.scenarios().begin("dropped (a.feature:6)".into());
    let sleep = sleep(open.lister(), open.reaper());
    let pid = sleep.group();
    drop(sleep);
    assert_eq!(
        open.started(),
        [],
        "a dropped guard takes its group off the list"
    );
    assert_eq!(
        waitid(WaitId::Pid(pid), SEEN).err(),
        Some(Errno::CHILD),
        "a dropped guard reaps its sleep"
    );
}

/// A watchdog that fires while a start is under way, between the start of its process and the
/// listing, waits for the listing, and then kills that process too.
fn fired_mid_start() {
    let (busy, held) = mpsc::channel::<()>();
    let (fired, fires) = mpsc::channel::<String>();
    let run = Watchdog::start_with(
        "a run".into(),
        MINUTE,
        move || {
            let _ = busy.send(());
        },
        move |text| fired.send(text).unwrap(),
    );
    let open = run.scenarios().begin("starting (a.feature:4)".into());
    let (lister, ended) = (open.lister(), open.reaper());
    let (started, spawned) = mpsc::channel::<()>();
    let (go, listing) = mpsc::channel::<()>();
    let starting = std::thread::spawn(move || {
        start::blocking(move || {
            let child = move || {
                let child = Sleep::start(ended);
                started.send(()).unwrap();
                // Between the start and the listing, until the fixture drops `go`.
                let _ = listing.recv_timeout(Duration::from_secs(30));
                child
            };
            lister.start(child, |child| Started::Group(child.group()))
        })
    });
    let spawned = spawned.recv_timeout(Duration::from_secs(30));
    let waited = spawned.map(|()| (run.fire(), held.recv_timeout(Duration::from_secs(30))));
    // The start is released and waited for, a minute at most, before any check can fail: what it
    // started is then this thread's to drop, before a panic ends the run.
    drop(go);
    let finished = poll(MINUTE, || starting.is_finished().then_some(()));
    let mut child = match finished.map(|()| starting.join()) {
        Some(Ok(child)) => child,
        Some(Err(panic)) => resume_unwind(panic),
        None => panic!("the start did not end in {MINUTE:?}"),
    };
    assert_eq!(spawned, Ok(()), "the start");
    let report = fires.recv_timeout(Duration::from_secs(30));
    let signal = child.reaped();
    let (fired, waited) = waited.unwrap();
    assert!(fired, "the watcher waits");
    assert_eq!(
        waited,
        Ok(()),
        "the watchdog, fired, waits for a start under way"
    );
    assert_eq!(
        report.as_deref(),
        Ok("a run did not end in 60s. Begun and not finished:\n  starting (a.feature:4)"),
        "the report of a run fired while a start was under way"
    );
    assert_eq!(
        signal,
        Some(Signal::KILL.as_raw()),
        "what a start lists after the watchdog fired is killed"
    );
    drop(child);
    drop(open);
    drop(run);
}
