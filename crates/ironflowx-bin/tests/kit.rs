//! The executor test kit: `ironflowx kit` against `tests/kit/subject.py`, which follows the
//! protocol, against the same subject with `--broken`, which breaks one rule per scenario, and
//! against each reference executor in `examples/`.

#[allow(dead_code)]
mod children;

use std::fs::{File, TryLockError};
use std::io::{self, Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;

/// Each scenario, in the kit's order, with the `docs/protocol.md` anchor it checks and how what
/// the kit observes of the broken subject begins: the flaw the scenario is there to catch.
const SCENARIOS: [(&str, &str, &str); 12] = [
    (
        "crash",
        "#begin-completed",
        "execution 2 reported step 1 again, though its BeginStep answered completed",
    ),
    (
        "once",
        "#steps",
        "BeginStep of the script's once step did not send once",
    ),
    (
        "lost-lease",
        "#conflict-lease",
        "after Conflict the subject sent CompleteRun on its lease",
    ),
    (
        "long-step",
        "#lease",
        "no Heartbeat that renews the lease while the step works within 10 s",
    ),
    (
        "retry",
        "#fail-step-retry",
        "after retry the subject sent BeginStep on its lease",
    ),
    (
        "final-failure",
        "#fail-step-failed",
        "the run ended failed with no code: the subject's own failure with 1 steps begun, not failed \
         with step 1's recorded failure",
    ),
    (
        "sleep",
        "#begin-sleeping",
        "after sleeping the subject sent ReleaseRun on its lease",
    ),
    (
        "relabel",
        "#conflict-lease",
        "after Conflict the subject sent BeginStep on its lease",
    ),
    (
        "step-timeout",
        "#conflict-lease",
        "after Conflict the subject sent BeginStep on its lease",
    ),
    ("drain", "#unavailable-drain", "the subject claimed again "),
    (
        "lost-answer",
        "#lost-answer",
        "no call of the subject on its lease after the answer it lost within 20 s",
    ),
    (
        "label",
        "#claim",
        "a ClaimRun named kit@v1,kit-too@v1,kit@v2,kit-too@v2, when IRONFLOWX_FUNCTIONS is \
         kit@v1,kit-too@v1",
    ),
];

struct Kit {
    code: Option<i32>,
    stdout: String,
    lines: Vec<Value>,
    stderr: String,
}

impl Kit {
    /// The `(scenario, result, rule)` of each line.
    fn results(&self) -> Vec<(&str, &str, &str)> {
        let lines = self.lines.iter();
        lines
            .map(|l| (text(l, "scenario"), text(l, "result"), text(l, "rule")))
            .collect()
    }
}

fn text<'a>(line: &'a Value, field: &str) -> &'a str {
    line[field].as_str().expect("a string")
}

fn kit(options: &[&str], subject: &[&str]) -> Kit {
    kit_with(None, options, subject)
}

/// The kit with the programs in `programs`, if any, in place of the system's.
fn kit_with(programs: Option<&Path>, options: &[&str], subject: &[&str]) -> Kit {
    let mut arguments = vec!["kit"];
    arguments.extend(options);
    arguments.push("--");
    arguments.extend(subject);
    ironflowx_with(programs, &arguments)
}

fn ironflowx(arguments: &[&str]) -> Kit {
    ironflowx_with(None, arguments)
}

/// The binary's directory comes first on `PATH`, which a subject inherits: `executor.sh` calls
/// the CLI by name. `programs`, if any, comes next.
fn ironflowx_with(programs: Option<&Path>, arguments: &[&str]) -> Kit {
    let binary = Path::new(env!("CARGO_BIN_EXE_ironflowx"));
    let mut paths = vec![binary.parent().expect("a directory").to_owned()];
    paths.extend(programs.map(Path::to_owned));
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut command = Command::new(binary);
    command
        .env("PATH", std::env::join_paths(paths).unwrap())
        .args(arguments);
    let output = children::output(command).unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    Kit {
        code: output.status.code(),
        lines: stdout
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect(),
        stdout,
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

const SUBJECT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/subject.py");

/// One run of the whole kit against each subject, shared by the tests that read it.
static FOLLOWS: LazyLock<Kit> = LazyLock::new(|| kit(&[], &["python3", SUBJECT]));
static BROKEN: LazyLock<Kit> = LazyLock::new(|| kit(&[], &["python3", SUBJECT, "--broken"]));

#[test]
fn a_subject_that_follows_the_protocol_passes_every_scenario() {
    let expected: Vec<_> = SCENARIOS
        .iter()
        .map(|(s, rule, _)| (*s, "pass", *rule))
        .collect();
    assert_eq!(FOLLOWS.results(), expected, "{}", FOLLOWS.stderr);
    assert_eq!(FOLLOWS.code, Some(0), "{}", FOLLOWS.stderr);
}

/// A reference executor with no argument is a kit subject (`docs/executors.md`): it passes every
/// scenario, and exits 0 each time the kit stops it.
fn a_reference_executor_passes_every_scenario(file: &str) {
    let executor = format!("{}/../../examples/{file}", env!("CARGO_MANIFEST_DIR"));
    let kit = kit(&[], &[&executor]);
    let expected: Vec<_> = SCENARIOS
        .iter()
        .map(|(s, rule, _)| (*s, "pass", *rule))
        .collect();
    assert_eq!(kit.results(), expected, "{}", kit.stderr);
    assert_eq!(kit.code, Some(0), "{}", kit.stderr);
    assert!(!kit.stderr.contains("the contract says"), "{}", kit.stderr);
}

#[test]
fn executor_py_passes_every_scenario() {
    a_reference_executor_passes_every_scenario("executor.py");
}

#[test]
fn executor_sh_passes_every_scenario() {
    a_reference_executor_passes_every_scenario("executor.sh");
}

/// A `ps` that fails says nothing of a process: `executor.sh` asks again, and does not take
/// itself for gone (#75). This one fails the first time it is asked about each process.
#[test]
fn executor_sh_asks_again_when_ps_fails() {
    let dir = tempfile::tempdir().unwrap();
    let asked = dir.path().join("asked");
    std::fs::create_dir(&asked).unwrap();
    let ps = format!(
        "#!/bin/sh\n\
         if [ \"$1 $2 $3\" = '-o stat= -p' ] && mkdir '{}'/\"$4\" 2>/dev/null; then exit 1; fi\n\
         exec /bin/ps \"$@\"\n",
        asked.display()
    );
    let path = dir.path().join("ps");
    std::fs::write(&path, ps).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let executor = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/executor.sh");
    let kit = kit_with(Some(dir.path()), &["--protocol", "0.4"], &[executor]);
    assert_eq!(kit.code, Some(0), "{}{}", kit.stdout, kit.stderr);
    assert!(!kit.stderr.contains("the contract says"), "{}", kit.stderr);
    let failed = std::fs::read_dir(&asked).unwrap().count();
    assert!(failed > 0, "the ps that fails was never asked");
}

#[test]
fn a_broken_subject_fails_every_scenario_and_each_names_its_rule() {
    let expected: Vec<_> = SCENARIOS
        .iter()
        .map(|(s, rule, _)| (*s, "fail", *rule))
        .collect();
    assert_eq!(BROKEN.results(), expected, "{}", BROKEN.stderr);
    // Each fails by the flaw it is there to catch, not by a subject that only went away.
    for (line, (scenario, _, flaw)) in BROKEN.lines.iter().zip(SCENARIOS) {
        let observed = text(line, "observed");
        assert!(observed.starts_with(flaw), "{scenario}: {observed}");
    }
    assert_eq!(BROKEN.code, Some(1), "{}", BROKEN.stderr);
}

#[test]
fn a_line_holds_its_five_fields_in_order_and_a_failure_what_was_observed() {
    for line in BROKEN.stdout.lines() {
        let at = |field: &str| line.find(&format!("\"{field}\":")).expect(field);
        let order = ["scenario", "result", "expected", "observed", "rule"].map(at);
        assert!(order.is_sorted() && order[0] == 1, "{line}");
    }
    let fields = |kit: &'static Kit, field| kit.lines.iter().map(move |line| text(line, field));
    assert!(fields(&BROKEN, "expected").eq(fields(&FOLLOWS, "expected")));
    assert!(fields(&BROKEN, "expected").all(|expected| !expected.is_empty()));
    let once = &BROKEN.lines[1];
    let observed = "BeginStep of the script's once step did not send once";
    assert_eq!(text(once, "observed"), observed);
    // The summary for people says the same, and where the rules are.
    let summary = format!("kit: once: FAIL #steps: {observed}\n");
    assert!(BROKEN.stderr.contains(&summary), "{}", BROKEN.stderr);
    assert!(
        BROKEN
            .stderr
            .contains("kit: 0 of 12 scenarios passed; the rules are in https://")
    );
    assert!(
        FOLLOWS
            .stderr
            .contains("kit: 12 of 12 scenarios passed; the rules are in https://")
    );
}

/// The contract's exit 0 on SIGTERM is no protocol rule, so no scenario fails by it: the kit says
/// so on stderr, for each process it stopped.
#[test]
fn a_subject_that_does_not_exit_0_on_sigterm_is_noted_on_stderr() {
    let note = "the subject exited on SIGTERM with exit status: 1: the contract says exit 0";
    for (scenario, _, _) in SCENARIOS {
        let line = format!("kit: {scenario}: {note}\n");
        assert!(BROKEN.stderr.contains(&line), "{}", BROKEN.stderr);
    }
    assert!(
        !FOLLOWS.stderr.contains("the contract says"),
        "{}",
        FOLLOWS.stderr
    );
}

/// How long a loaded machine may take to do what takes a moment on an idle one: the kit to start
/// its subject, or to end. The kit took up to 8.9 s to start its subject beside eight other runs
/// of this test binary, where it takes 0.1 s alone.
const LOADED: Duration = Duration::from_secs(60);

/// A process the test started, which ends with the test, a panic included (foundation's
/// `CODING_STANDARDS.md`, "A test's processes end with it"). Dropped, it sends the process
/// `signal`, then SIGKILL if it has not exited within 10 s, and reaps it. It does not panic there,
/// and each of its waits has an end: it writes to stderr a kill that fails or a process that does
/// not end.
struct Guard {
    child: Child,
    /// What ends it: SIGKILL, or SIGTERM for the kit, which ends its subjects first.
    signal: Signal,
}

impl Guard {
    fn new(child: Child, signal: Signal) -> Self {
        Self { child, signal }
    }

    /// Its exit status, if it exits within `bound`.
    fn exits_within(&mut self, bound: Duration) -> Option<ExitStatus> {
        let late = Instant::now() + bound;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < late => std::thread::sleep(Duration::from_millis(10)),
                _ => return None,
            }
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        // A failure here leaves the process to the SIGKILL, which reports its own.
        let _ = kill_process(Pid::from_child(&self.child), self.signal);
        if self.exits_within(Duration::from_secs(10)).is_some() {
            return;
        }
        let killed = self.child.kill();
        let ended = self.exits_within(Duration::from_secs(10)).is_some();
        if killed.is_err() || !ended {
            let id = self.child.id();
            let _ = writeln!(io::stderr(), "process {id} did not end: {killed:?}");
        }
    }
}

/// The status of `python3 <arguments>`, a Python executor and what runs it, after a SIGTERM once
/// it has sent its claim and, if `waiting` names a file, once that file exists. The engine here
/// never answers. It must exit within 5 s of the signal.
fn stopped_in_a_claim(arguments: &[&str], waiting: Option<&Path>) -> ExitStatus {
    // Each executor gives up a call after 60 s of silence, which also ends its wait. A SIGTERM up
    // to 55 s after the start leaves the 5 s that follow it to the SIGTERM alone: every wait
    // before it ends by then.
    let late = Instant::now() + Duration::from_secs(55);
    let engine = TcpListener::bind("127.0.0.1:0").unwrap();
    engine.set_nonblocking(true).unwrap();
    let mut command = Command::new("python3");
    command
        .args(arguments)
        .env(
            "IRONFLOWX_URL",
            format!("http://{}", engine.local_addr().unwrap()),
        )
        .env("IRONFLOWX_KEY", "key")
        .env("IRONFLOWX_FUNCTIONS", "kit@v1")
        .stdin(Stdio::null());
    let mut child = Guard::new(children::spawn(command).unwrap(), Signal::KILL);
    let mut runs_until = |what: &str, done: &mut dyn FnMut() -> bool| {
        while !done() {
            if let Some(status) = child.child.try_wait().unwrap() {
                panic!("{arguments:?} exited with {status} before {what}");
            }
            assert!(Instant::now() < late, "{arguments:?}: no {what} in 55 s");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut claim = None;
    runs_until("claim", &mut || {
        claim = match engine.accept() {
            Ok(accepted) => Some(accepted),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
            Err(e) => panic!("the engine's accept: {e}"),
        };
        claim.is_some()
    });
    let (mut claim, _) = claim.unwrap();
    // macOS, as BSD does, gives an accepted socket the listener's O_NONBLOCK.
    claim.set_nonblocking(false).unwrap();
    // At least a moment: 0 is no timeout to set_read_timeout.
    let left = late.saturating_duration_since(Instant::now());
    let left = left.max(Duration::from_millis(1));
    claim.set_read_timeout(Some(left)).unwrap();
    assert_ne!(claim.read(&mut [0; 1024]).unwrap(), 0);
    // It has sent its claim, so its SIGTERM handler is set.
    if let Some(waiting) = waiting {
        runs_until("wait for the claim's answer", &mut || waiting.exists());
    }
    // Taken before the signal, so a pause of the test between the two counts against the 5 s.
    let sent = Instant::now();
    // A pause of the test can come between the last check and here.
    assert!(
        sent < late,
        "{arguments:?}: SIGTERM more than 55 s after the start"
    );
    kill_process(Pid::from_child(&child.child), Signal::TERM).unwrap();
    let status = child.exits_within(Duration::from_secs(5).saturating_sub(sent.elapsed()));
    let status =
        status.unwrap_or_else(|| panic!("{arguments:?} did not exit within 5 s of SIGTERM"));
    // A pause can also come between the exit and the look at it: seen later, it could be one by
    // the executor's own timeout.
    let seen = sent.elapsed();
    assert!(
        seen < Duration::from_secs(5),
        "{arguments:?}: its exit was seen {seen:?} after SIGTERM"
    );
    status
}

/// SIGTERM can land just before the claim's wait begins, and interrupt nothing. A Python executor
/// that only raises from its handler then exits when the claim is answered, up to 20 seconds late.
/// `lost_wake.py` makes that certain, and says when the wait has begun.
fn a_sigterm_that_interrupts_nothing_still_ends_the_claim(executor: &str) {
    let lost_wake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/lost_wake.py");
    let dir = tempfile::tempdir().unwrap();
    let waiting = dir.path().join("waiting");
    let arguments = [lost_wake, waiting.to_str().unwrap(), executor];
    let status = stopped_in_a_claim(&arguments, Some(&waiting));
    assert_eq!(status.code(), Some(0), "{executor}: {status}");
}

#[test]
fn a_sigterm_that_interrupts_nothing_still_ends_the_subjects_claim() {
    a_sigterm_that_interrupts_nothing_still_ends_the_claim(SUBJECT);
}

/// The subject's timer ticks every 0.5 s. A tick in the last part of Python's exit, where SIGALRM
/// has its default action again, ends the subject by the signal, and its exit status is lost.
/// `slow_exit.py` makes that part take 1 s, so a timer still armed there is certain to tick.
#[test]
fn the_subjects_timer_does_not_end_it_as_python_exits() {
    let slow_exit = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/slow_exit.py");
    let status = stopped_in_a_claim(&[slow_exit, SUBJECT], None);
    assert_eq!(status.code(), Some(0), "{status}");
    let status = stopped_in_a_claim(&[slow_exit, SUBJECT, "--broken"], None);
    assert_eq!(status.code(), Some(1), "--broken: {status}");
}

#[test]
fn a_sigterm_that_interrupts_nothing_still_ends_executor_pys_claim() {
    let executor = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/executor.py");
    a_sigterm_that_interrupts_nothing_still_ends_the_claim(executor);
}

/// TEN-3: the key a subject is given is delivered in its `IRONFLOWX_KEY` alone. The subject here
/// writes its key to a file and exits, so each scenario starts one and fails as soon as it looks.
#[test]
fn the_kit_prints_no_key_it_gave_a_subject() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("keys");
    let subject = r#"echo "$IRONFLOWX_KEY" >>"$0""#;
    let kit = kit(&[], &["sh", "-c", subject, keys.to_str().unwrap()]);
    assert_eq!(kit.code, Some(1), "{}", kit.stderr);
    let keys = std::fs::read_to_string(&keys).unwrap();
    let keys: Vec<&str> = keys.lines().collect();
    assert!(keys.len() >= SCENARIOS.len(), "{keys:?}");
    for (at, key) in keys.iter().enumerate() {
        assert!(key.starts_with("ixk_") && key.len() > 43, "a key");
        // Each process has a key of its own.
        assert!(!keys[..at].contains(key), "the same key twice");
        // No part of it either: the secret is what follows the key ID.
        let secret = &key[key.len() - 43..];
        assert!(!kit.stdout.contains(secret) && !kit.stderr.contains(secret));
    }
}

/// The subject here exits at once, so each scenario that runs fails as soon as it looks.
#[test]
fn protocol_skips_the_scenarios_of_later_releases() {
    let kit = kit(&["--protocol", "0.5"], &["true"]);
    let results: Vec<_> = kit
        .results()
        .iter()
        .map(|(s, result, _)| (*s, *result))
        .collect();
    let expected: Vec<_> = SCENARIOS
        .iter()
        .map(|(s, _, _)| match *s {
            "sleep" | "step-timeout" => (*s, "skipped"),
            _ => (*s, "fail"),
        })
        .collect();
    assert_eq!(results, expected, "{}", kit.stderr);
    let sleep = &kit.lines[6];
    let skipped = "skipped: it tests the protocol of 0.6, after --protocol 0.5";
    assert_eq!(text(sleep, "observed"), skipped);
    let relabel = text(&kit.lines[7], "observed");
    assert!(
        relabel.starts_with("the subject exited (exit status: 0) before "),
        "{relabel}"
    );
    assert_eq!(kit.code, Some(1));
    assert!(
        kit.stderr.contains("kit: 0 of 10 scenarios passed"),
        "{}",
        kit.stderr
    );
}

fn envelope(kit: &Kit) -> Value {
    let last = kit.stderr.lines().last().expect("an envelope");
    serde_json::from_str(last).expect("the envelope")
}

#[test]
fn a_subject_that_cannot_start_and_a_bad_command_line_are_usage_errors() {
    let missing = kit(&[], &["/nonexistent/kit-subject"]);
    assert_eq!((missing.code, missing.stdout.as_str()), (Some(2), ""));
    let message = text(&envelope(&missing), "message").to_owned();
    assert!(
        message.starts_with("cannot start the subject, /nonexistent/kit-subject: "),
        "{message}"
    );

    let early = kit(&["--protocol", "0.3"], &["true"]);
    assert_eq!((early.code, early.stdout.as_str()), (Some(2), ""));
    let message = text(&envelope(&early), "message").to_owned();
    assert!(
        message.contains("the step protocol began in release 0.4"),
        "{message}"
    );

    for arguments in [&["kit"][..], &["kit", "--"], &["kit", "true"]] {
        let no_subject = ironflowx(arguments);
        assert_eq!(
            (no_subject.code, no_subject.stdout.as_str()),
            (Some(2), ""),
            "{arguments:?}"
        );
        assert_eq!(envelope(&no_subject)["code"], "invalid", "{arguments:?}");
    }
}

/// The subject of `a_signal_to_the_kit_ends_its_subject_too`, which never claims. It is one process
/// and no child of the test, which sees whether it runs without its PID: that is not the test's to
/// use once the kit has reaped it. The kit's stderr, its subject's stdout and stderr too, is a file
/// the test locks before the kit starts. A lock belongs to an open file, which a child shares from
/// its start (flock(2)): it is held while the kit or its subject runs. The subject runs while the
/// test holds `alive` locked, so it ends with the test, however the kit and the test end. Dropped,
/// this unlocks `alive`, waits up to `LOADED` for the subject to end, and writes to stderr a
/// subject that does not, with the PID it gave, or a look at the lock that fails. It does not kill
/// the subject: that PID is not the test's to use, and once the subject has ended, another process
/// can have it.
struct Subject {
    alive: File,
    err: PathBuf,
    started: PathBuf,
}

impl Subject {
    /// The subject, for `python3 -c`, with the directory as its argument. It makes `started`, with
    /// its PID, once it has seen that its stderr is the file the test locked, which the kit, given
    /// no path, cannot open again, and that the test holds `alive` locked.
    const SCRIPT: &str = r#"
import fcntl, os, sys, time
err = os.stat(os.path.join(sys.argv[1], "err"))
if os.fstat(2)[1:3] != err[1:3]:
    sys.exit("the subject's stderr is not the kit's")
alive = open(os.path.join(sys.argv[1], "alive"))
started = os.path.join(sys.argv[1], "started")
while True:
    try:
        fcntl.flock(alive, fcntl.LOCK_SH | fcntl.LOCK_NB)
        break
    except BlockingIOError:
        if not os.path.exists(started):
            with open(started + ".new", "w") as pid:
                pid.write(str(os.getpid()))
            os.rename(started + ".new", started)
        time.sleep(0.1)
"#;

    /// It, and the kit's stderr, locked. Only the kit's command may hold that file: a copy of it
    /// kept here would hold the lock once the kit and its subject end.
    fn new(dir: &Path) -> (Self, File) {
        let alive = File::create(dir.join("alive")).unwrap();
        alive.lock().unwrap();
        let err = dir.join("err");
        let stderr = File::create(&err).unwrap();
        stderr.lock().unwrap();
        let started = dir.join("started");
        (
            Self {
                alive,
                err,
                started,
            },
            stderr,
        )
    }

    /// Whether the kit or its subject runs. A shared lock needs only a file open to read, on every
    /// filesystem.
    fn runs(&self) -> io::Result<bool> {
        match File::open(&self.err)?.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

impl Drop for Subject {
    fn drop(&mut self) {
        let _ = self.alive.unlock();
        let late = Instant::now() + LOADED;
        loop {
            let message = match self.runs() {
                Ok(false) => return,
                Ok(true) if Instant::now() < late => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Ok(true) => {
                    let pid = std::fs::read_to_string(&self.started).unwrap_or_default();
                    format!(
                        "the kit's subject, which gave the PID {pid:?}, did not end in {LOADED:?}"
                    )
                }
                Err(e) => format!("the test cannot see whether the kit's subject ends: {e}"),
            };
            let _ = writeln!(io::stderr(), "{message}");
            return;
        }
    }
}

/// A subject is the leader of its own process group, so a signal to the kit's does not reach
/// it: the kit ends it.
#[test]
fn a_signal_to_the_kit_ends_its_subject_too() {
    let dir = tempfile::tempdir().unwrap();
    let (subject, stderr) = Subject::new(dir.path());
    // Its output goes to files: a subject that outlived the kit would hold a pipe open.
    let out = dir.path().join("out");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ironflowx"));
    command
        .args(["kit", "--", "python3", "-c", Subject::SCRIPT])
        .arg(dir.path())
        .stdin(Stdio::null())
        .stdout(File::create(&out).unwrap())
        .stderr(stderr);
    let mut kit = Guard::new(children::spawn(command).unwrap(), Signal::TERM);
    // The kit holds its stderr until it exits. The lock is free a moment before the exit can be
    // seen; where it reads free while the kit runs on, a child does not share it, as on Linux's
    // NFS, and the test cannot see the subject.
    if !subject.runs().unwrap() {
        let status = kit.exits_within(LOADED);
        let stderr = std::fs::read_to_string(&subject.err).unwrap();
        match status {
            Some(status) => {
                panic!("the kit exited with {status} before its subject started: {stderr}")
            }
            None => panic!(
                "file locks in {} do not pass to a child",
                dir.path().display()
            ),
        }
    }
    let late = Instant::now() + LOADED;
    while !subject.started.exists() {
        if let Some(status) = kit.child.try_wait().unwrap() {
            let stderr = std::fs::read_to_string(&subject.err).unwrap();
            panic!("the kit exited with {status} before its subject started: {stderr}");
        }
        // A subject that fails before it starts writes why to the kit's stderr, and the kit can
        // run on.
        if Instant::now() >= late {
            let stderr = std::fs::read_to_string(&subject.err).unwrap();
            panic!("the subject did not start in {LOADED:?}: {stderr}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    kill_process(Pid::from_child(&kit.child), Signal::TERM).unwrap();
    let status = kit.exits_within(LOADED);
    let status = status.unwrap_or_else(|| panic!("the kit ran on {LOADED:?} after SIGTERM"));
    assert!(!subject.runs().unwrap(), "the subject outlived the kit");
    let stderr = std::fs::read_to_string(&subject.err).unwrap();
    // The subject writes nothing: a traceback is an error of its own, which ended it, not the kit.
    assert!(
        !stderr.contains("Traceback"),
        "the subject failed on its own: {stderr}"
    );
    assert_eq!(status.code(), Some(8), "{stderr}");
    let envelope: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    let message = "a signal stopped the kit before every scenario ran";
    assert_eq!(envelope["message"], message, "{stderr}");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "");
}
