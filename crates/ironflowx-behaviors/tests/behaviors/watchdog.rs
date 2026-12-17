//! A bound on a whole run, kept off the thread that runs its scenarios. That thread also prints
//! them, so once it blocks, the last line of the log is only the last one printed, and names no
//! scenario step that hangs (#53). A run that outlasts its bound is failed here instead, with the
//! scenarios it had begun and not finished.

use std::collections::BTreeMap;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process, kill_process_group};

use super::start;
use super::wait::poll;

/// A process a scenario started, to kill if its run is failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    Process(Pid),
    /// The leader of a process group, and every process in it.
    Group(Pid),
}

/// Kills each of `started` with SIGKILL. One that has ended is not an error here.
fn kill(started: &[Started]) {
    for one in started {
        let _ = match *one {
            Started::Process(pid) => kill_process(pid, Signal::KILL),
            Started::Group(pid) => kill_process_group(pid, Signal::KILL),
        };
    }
}

/// The scenarios begun and not finished, each with what it started.
type Open = Arc<Mutex<BTreeMap<String, Vec<Started>>>>;

/// Puts `process` on what `scenario` started.
fn list(open: &Open, scenario: &str, process: Started) {
    let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
    open.entry(scenario.to_owned()).or_default().push(process);
}

/// Takes `process` off what `scenario` started, if the scenario is still open.
fn end(open: &Open, scenario: &str, process: Started) {
    let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(started) = open.get_mut(scenario) {
        started.retain(|one| *one != process);
    }
}

/// A run's bound, from `start` until it is dropped.
pub struct Watchdog {
    open: Open,
    ended: Option<Sender<()>>,
    watcher: Option<JoinHandle<()>>,
}

impl Watchdog {
    /// Watches a run, named by `what`. If it is not dropped within `bound`, it prints the
    /// scenarios still open, kills what they started and exits the process with status 1.
    pub fn start(what: String, bound: Duration) -> Self {
        Self::start_with(what, bound, |report| {
            eprintln!("{report}");
            std::process::exit(1)
        })
    }

    /// As `start`, but a run that outlasts its bound is given to `expired`, as the report of it.
    fn start_with(
        what: String,
        bound: Duration,
        expired: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        let open = Open::default();
        let (ended, end) = mpsc::channel::<()>();
        let watched = open.clone();
        let watcher = std::thread::spawn(move || {
            if end.recv_timeout(bound) != Err(RecvTimeoutError::Timeout) {
                return;
            }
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
            expired(report);
        });
        Self {
            open,
            ended: Some(ended),
            watcher: Some(watcher),
        }
    }

    /// Where the run's scenarios say they begin.
    pub fn scenarios(&self) -> Scenarios {
        Scenarios(self.open.clone())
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
pub struct Scenarios(Open);

impl Scenarios {
    /// A scenario begins: it is open until what this returns is dropped.
    pub fn begin(&self, scenario: String) -> Begun {
        let mut open = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        open.insert(scenario.clone(), Vec::new());
        Begun {
            open: self.0.clone(),
            scenario,
        }
    }
}

/// An open scenario of a watched run.
pub struct Begun {
    open: Open,
    scenario: String,
}

impl Begun {
    /// The scenario, as the watchdog and a wait that runs out name it.
    pub fn name(&self) -> &str {
        &self.scenario
    }

    /// A process the scenario started, for the watchdog to kill. It is the scenario's to say when
    /// it `ended`, before it reaps it: a reaped process's ID may be another's.
    pub fn started(&self, process: Started) {
        list(&self.open, &self.scenario, process);
    }

    /// `started`, for the starter thread (`start`), which lists a process as soon as its start
    /// returns.
    pub fn lister(&self) -> impl Fn(Started) + Send + 'static {
        let (open, scenario) = (self.open.clone(), self.scenario.clone());
        move |process| list(&open, &scenario, process)
    }

    /// A process the scenario is about to reap: not the watchdog's to kill any more.
    pub fn ended(&self, process: Started) {
        end(&self.open, &self.scenario, process);
    }

    /// `ended`, for a thread that outlives this borrow, as a teardown's does.
    pub fn reaper(&self) -> impl Fn(Started) + Send + 'static {
        let (open, scenario) = (self.open.clone(), self.scenario.clone());
        move |process| end(&open, &scenario, process)
    }

    /// Kills what the scenario started and has not `ended`, as the watchdog would: for a teardown
    /// that ran out of time. No process is reaped meanwhile: `ended` waits for this to return.
    pub fn kill(&self) {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(started) = open.get(&self.scenario) {
            kill(started);
        }
    }
}

impl Drop for Begun {
    fn drop(&mut self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.remove(&self.scenario);
    }
}

/// The watchdog on runs made for it: one that ends in time, and one that does not.
pub fn fixtures() {
    let (fired, fires) = mpsc::channel::<String>();
    let report = fired.clone();
    let quick = Watchdog::start_with("a quick run".into(), Duration::from_secs(60), move |text| {
        report.send(text).unwrap();
    });
    drop(quick.scenarios().begin("begun (a.feature:1)".into()));
    drop(quick);
    assert!(fires.try_recv().is_err(), "a run that ended was failed");

    let sleep = || {
        let mut sleep = Command::new("sleep");
        sleep.arg("600").process_group(0);
        start::blocking(move || start::spawn(&mut sleep).unwrap())
    };
    let mut child = sleep();
    let slow = Watchdog::start_with(
        "a slow run".into(),
        Duration::from_millis(50),
        move |text| {
            fired.send(text).unwrap();
        },
    );
    let scenarios = slow.scenarios();
    drop(scenarios.begin("finished (a.feature:1)".into()));
    let open = scenarios.begin("open (a.feature:2)".into());
    open.started(Started::Group(Pid::from_child(&child)));
    let report = fires.recv_timeout(Duration::from_secs(30));
    let status = poll(Duration::from_secs(10), || child.try_wait().unwrap());
    if status.is_none() {
        let _ = child.kill();
    }
    assert_eq!(
        report.as_deref(),
        Ok("a slow run did not end in 50ms. Begun and not finished:\n  open (a.feature:2)"),
        "the report of a run that outlasts its bound"
    );
    assert_eq!(
        status.and_then(|status| status.signal()),
        Some(Signal::KILL.as_raw()),
        "what an open scenario started is killed"
    );
    drop(open);
    drop(slow);

    // A scenario's own kill takes what it started, and not what it has said ended.
    let (mut kept, mut left) = (sleep(), sleep());
    let run = Watchdog::start_with("a run".into(), Duration::from_secs(60), |_| {});
    let open = run.scenarios().begin("open (a.feature:3)".into());
    let (kept_group, left_group) = (Pid::from_child(&kept), Pid::from_child(&left));
    open.started(Started::Group(kept_group));
    open.started(Started::Group(left_group));
    let ended = open.reaper();
    std::thread::spawn(move || ended(Started::Group(kept_group)))
        .join()
        .unwrap();
    open.kill();
    let killed = poll(Duration::from_secs(10), || left.try_wait().unwrap());
    assert_eq!(
        killed.and_then(|status| status.signal()),
        Some(Signal::KILL.as_raw()),
        "what a scenario started is killed by it"
    );
    assert_eq!(kept.try_wait().unwrap(), None, "what it said ended is not");
    kept.kill().unwrap();
    kept.wait().unwrap();
}
