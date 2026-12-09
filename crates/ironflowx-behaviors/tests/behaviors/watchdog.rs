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
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process, kill_process_group};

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
    pub fn started(&self, started: Started) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.entry(self.scenario.clone()).or_default().push(started);
    }

    /// A process the scenario is about to reap, or has: not the watchdog's to kill any more.
    pub fn ended(&self, ended: Started) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(started) = open.get_mut(&self.scenario) {
            started.retain(|one| *one != ended);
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

    let mut child = Command::new("sleep")
        .arg("600")
        .process_group(0)
        .spawn()
        .unwrap();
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
    let killed = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if killed.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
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
}
