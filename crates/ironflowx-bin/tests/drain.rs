//! #99: each reference executor, and the kit's own subject, claims no more once a claim's refusal
//! says the engine is stopping (`#unavailable-drain`): by its reason, `engine_stopping`, or, from
//! an engine of 0.7.0 or earlier, which names no reason, by the text in its message or, from a
//! door that has stopped serving, in its hint. A door here answers every claim with one refusal:
//! the kit's `drain` scenario drains an engine of this build, which sends the reason and the text
//! together, so it cannot tell which of them a subject reads. A lease call refused so is sent
//! again, as any `Unavailable`.

#[allow(dead_code)]
mod children;
#[path = "../../../vendor/foundation/crates/ironflowx-doors/tests/common/mod.rs"]
#[allow(dead_code)]
mod common;

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{KEY, Recording, serving};
use ironflowx_core::ErrorKind;
use ironflowx_proto::{OpError, wire};
use rustix::process::{Pid, Signal, kill_process};

const STOPPING: &str = "the engine is stopping";

/// Each subject, as the kit starts it.
const EXECUTOR_SH: &[&str] = &[concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../examples/executor.sh"
)];
const EXECUTOR_PY: &[&str] = &[concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../examples/executor.py"
)];
const SUBJECT: &[&str] = &[
    "python3",
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/subject.py"),
];

/// How long a subject has to send a call again: each pauses a second at most, but a loaded
/// machine is slow to start one.
const AGAIN: Duration = Duration::from_secs(20);

/// One kit subject, claiming from the door at `url`, ended when dropped.
struct Running {
    child: Child,
    file: String,
}

impl Running {
    fn start(subject: &[&str], url: &str) -> Self {
        Self::start_with(subject, url, &[])
    }

    /// The same, with `env` beside what a kit subject is given.
    fn start_with(subject: &[&str], url: &str, env: &[(&str, &str)]) -> Self {
        // `executor.sh` calls the CLI by name.
        let binary = Path::new(env!("CARGO_BIN_EXE_ironflowx"));
        let mut paths = vec![binary.parent().expect("a directory").to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let mut command = Command::new(subject[0]);
        command
            .args(&subject[1..])
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("IRONFLOWX_URL", url)
            .env("IRONFLOWX_KEY", KEY)
            .env("IRONFLOWX_FUNCTIONS", "kit@v1")
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let path = subject.last().expect("a subject");
        Self {
            child: children::spawn(command).unwrap(),
            file: path.rsplit('/').next().expect("a name").to_owned(),
        }
    }

    /// Its exit status, if it exits within `within`.
    fn exits_within(&mut self, within: Duration) -> Option<ExitStatus> {
        let late = Instant::now() + within;
        while Instant::now() < late {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// Waits for `done` while it runs: it fails as soon as the subject exits, or after `AGAIN`.
    fn runs_until(&mut self, what: &str, done: impl Fn() -> bool) {
        let late = Instant::now() + AGAIN;
        while !done() {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("{} exited with {status} before {what}", self.file);
            }
            assert!(
                Instant::now() < late,
                "{}: no {what} in {AGAIN:?}",
                self.file
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits for `done`, which the subject may have brought about just before it exited: it fails
    /// after `AGAIN`.
    fn waits_for(&self, what: &str, done: impl Fn() -> bool) {
        let late = Instant::now() + AGAIN;
        while !done() {
            assert!(
                Instant::now() < late,
                "{}: no {what} in {AGAIN:?}",
                self.file
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// SIGTERM, and the subject exits 0, as the kit subject contract asks.
    fn stops(mut self) {
        kill_process(Pid::from_child(&self.child), Signal::TERM).unwrap();
        self.exits_0("SIGTERM");
    }

    /// It exits 0 within 5 s of `what`.
    fn exits_0(&mut self, what: &str) {
        let status = self.exits_within(Duration::from_secs(5));
        let file = &self.file;
        let status = status.unwrap_or_else(|| panic!("{file} still runs 5 s after {what}"));
        assert_eq!(status.code(), Some(0), "{file} after {what}: {status}");
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The doors' stub, refusing every call with one refusal.
struct Refusing {
    url: String,
    door: Arc<Recording>,
    _runtime: tokio::runtime::Runtime,
}

impl Refusing {
    fn serve(refusal: OpError) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (addr, door): (SocketAddr, _) = runtime.block_on(serving(Err(refusal)));
        Self {
            url: format!("http://{addr}"),
            door,
            _runtime: runtime,
        }
    }

    /// How many claims it has been sent.
    fn claims(&self) -> usize {
        let requests = self.door.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| r.starts_with("ClaimRunRequest"))
            .count()
    }
}

fn unavailable(message: &str, hint: Option<&str>, reason: Option<&str>) -> OpError {
    OpError {
        kind: ErrorKind::Unavailable,
        message: message.into(),
        hint: hint.map(str::to_owned),
        reason: reason.map(str::to_owned),
    }
}

/// A refusal that says the engine is stopping ends the claims: one claim, then exit 0.
fn claims_once_then_exits_0(subject: &[&str], refusal: OpError) {
    let door = Refusing::serve(refusal.clone());
    let mut running = Running::start(subject, &door.url);
    let file = running.file.clone();
    let status = running.exits_within(Duration::from_secs(10));
    let status = status.unwrap_or_else(|| panic!("{file} still claims after {refusal:?}"));
    assert_eq!(status.code(), Some(0), "{file} after {refusal:?}: {status}");
    assert_eq!(door.claims(), 1, "{file} after {refusal:?}");
}

/// Any other refusal `Unavailable` is a pause: the subject claims again, until SIGTERM.
fn claims_again(subject: &[&str], refusal: OpError) {
    let door = Refusing::serve(refusal);
    let mut running = Running::start(subject, &door.url);
    running.runs_until("second claim", || door.claims() >= 2);
    running.stops();
}

/// 0.7.1's drain with other text: the reason alone says it.
fn the_reason_alone_ends_the_claims(subject: &[&str]) {
    let refusal = unavailable("draining", None, Some("engine_stopping"));
    claims_once_then_exits_0(subject, refusal);
}

/// An engine of 0.7.0 or earlier names no reason: it says it in the message.
fn the_message_alone_ends_the_claims(subject: &[&str]) {
    let hint = Some("claim again once the engine is back");
    claims_once_then_exits_0(subject, unavailable(STOPPING, hint, None));
}

/// A door of 0.7.0 or earlier that has stopped serving says it in the hint.
fn the_hint_alone_ends_the_claims(subject: &[&str]) {
    let refusal = unavailable("the engine is unavailable", Some(STOPPING), None);
    claims_once_then_exits_0(subject, refusal);
}

/// No reason and no text of a drain: the engine is only unavailable.
fn another_unavailable_is_claimed_again(subject: &[&str]) {
    claims_again(
        subject,
        unavailable("the engine is unavailable", None, None),
    );
}

/// A reason is what a client branches on: the text counts only when there is none.
fn the_text_with_another_reason_is_claimed_again(subject: &[&str]) {
    let refusal = unavailable(STOPPING, Some(STOPPING), Some("future_code"));
    claims_again(subject, refusal);
}

/// What the door answers a claim: one run, whose input is a step script of one step. It is as
/// much of a claim as a subject reads.
const CLAIM: &str = r#"{"claim":{"lease":{"run":"0190b5f0-0000-7000-8000-000000000006","execution":1},"function":"kit","code":"v1","input":"[{\"name\":\"a\"}]","renew_after_seconds":20}}"#;

/// A door that answers each call with what `answers` gives for its method, and refuses each call
/// it gives none for as a door that has stopped serving does: `Unavailable`, the reason
/// `engine_stopping`, the text in the hint. The method of each call, in order.
struct Granting {
    url: String,
    methods: Arc<Mutex<Vec<String>>>,
}

/// Grants each claim [`CLAIM`].
fn claims(method: &str) -> Option<String> {
    (method == "ClaimRun").then(|| CLAIM.into())
}

/// Answers each claim that no run is due.
fn nothing_due(method: &str) -> Option<String> {
    (method == "ClaimRun").then(|| "{}".into())
}

/// Grants each claim, and answers `ReleaseRun`.
fn releases(method: &str) -> Option<String> {
    match method {
        "ReleaseRun" => Some(r#"{"due_at":"2026-12-16T00:00:00Z"}"#.into()),
        _ => claims(method),
    }
}

/// Grants each claim, answers `ReleaseRun`, and has each step run, with no deadline.
fn begins(method: &str) -> Option<String> {
    match method {
        "BeginStep" => Some(r#"{"run":{}}"#.into()),
        _ => releases(method),
    }
}

/// The same, with a deadline 2 to 3 s after the step begins: [`timestamp`] keeps whole seconds.
fn begins_with_a_deadline(method: &str) -> Option<String> {
    match method {
        "BeginStep" => {
            let at = timestamp(SystemTime::now() + Duration::from_secs(3));
            Some(format!(r#"{{"run":{{"timeout_at":"{at}"}}}}"#))
        }
        _ => releases(method),
    }
}

/// A time as the engine writes one, as 2026-12-16T00:00:03Z: Howard Hinnant's `civil_from_days`.
fn timestamp(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (rest / 3_600, rest / 60 % 60, rest % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

impl Granting {
    fn serve(answers: fn(&str) -> Option<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let methods = Arc::new(Mutex::new(Vec::new()));
        let seen = methods.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let seen = seen.clone();
                std::thread::spawn(move || answer(stream, answers, &seen));
            }
        });
        Self { url, methods }
    }

    fn sent(&self, method: &str) -> usize {
        let methods = self.methods.lock().unwrap();
        methods.iter().filter(|m| *m == method).count()
    }
}

/// Reads one request, answers it and ends the connection.
fn answer(
    mut stream: TcpStream,
    answers: fn(&str) -> Option<String>,
    seen: &Mutex<Vec<String>>,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split(' ').nth(1).unwrap_or_default();
    let method = path.rsplit('/').next().unwrap_or_default().to_owned();
    let mut length = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim_end().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    reader.read_exact(&mut vec![0; length])?;
    let (status, body) = if let Some(body) = answers(&method) {
        ("200 OK", body.into_bytes())
    } else {
        let refusal = OpError {
            reason: Some(OpError::ENGINE_STOPPING.into()),
            ..unavailable("the engine is unavailable", Some(STOPPING), None)
        };
        (
            "503 Service Unavailable",
            wire::connect_error(&refusal).to_json().to_vec(),
        )
    };
    seen.lock().unwrap().push(method);
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    stream.shutdown(Shutdown::Both)
}

/// A lease call is no claim: refused as the engine stops, it is sent again.
fn a_lease_call_a_stopped_door_refuses_is_sent_again(subject: &[&str]) -> (Granting, Running) {
    let door = Granting::serve(claims);
    let mut running = Running::start(subject, &door.url);
    running.runs_until("second BeginStep", || door.sent("BeginStep") >= 2);
    assert_eq!(door.sent("ClaimRun"), 1, "{}", running.file);
    (door, running)
}

/// Runs `term_in_finalizer.py`, which sends the Python subject at `path` SIGTERM from inside the
/// finalizer of its second refusal while its global `flag`, if any, is true. Python drops the
/// `Stopping` that the handler raises there.
const TERM_IN_FINALIZER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/kit/term_in_finalizer.py"
);

fn term_in_finalizer<'a>(path: &'a str, flag: Option<&'a str>) -> Vec<&'a str> {
    let mut command = vec!["python3", TERM_IN_FINALIZER];
    command.extend(flag.map(|flag| ["--while", flag]).into_iter().flatten());
    command.push(path);
    command
}

/// A SIGTERM whose `Stopping` was dropped while the subject claimed again still ends it.
fn a_dropped_stop_ends_the_claims(path: &str, flag: Option<&str>) {
    let door = Refusing::serve(unavailable("the engine is unavailable", None, None));
    let mut running = Running::start(&term_in_finalizer(path, flag), &door.url);
    running.waits_for("second refused claim", || door.claims() >= 2);
    running.exits_0("its second refused claim");
}

/// A SIGTERM whose `Stopping` was dropped while the subject sent a step's call again still gives
/// the run back.
fn a_dropped_stop_releases_the_run(path: &str, flag: &str) {
    let door = Granting::serve(releases);
    let mut running = Running::start(&term_in_finalizer(path, Some(flag)), &door.url);
    running.waits_for("second refused BeginStep", || door.sent("BeginStep") >= 2);
    running.exits_0("its second refused BeginStep");
    assert_eq!(door.sent("ReleaseRun"), 1, "{}", running.file);
}

#[test]
fn executor_sh_stops_claiming_by_the_reason_alone() {
    the_reason_alone_ends_the_claims(EXECUTOR_SH);
}

#[test]
fn executor_py_stops_claiming_by_the_reason_alone() {
    the_reason_alone_ends_the_claims(EXECUTOR_PY);
}

#[test]
fn subject_stops_claiming_by_the_reason_alone() {
    the_reason_alone_ends_the_claims(SUBJECT);
}

#[test]
fn executor_sh_stops_claiming_by_the_message_alone() {
    the_message_alone_ends_the_claims(EXECUTOR_SH);
}

#[test]
fn executor_py_stops_claiming_by_the_message_alone() {
    the_message_alone_ends_the_claims(EXECUTOR_PY);
}

#[test]
fn subject_stops_claiming_by_the_message_alone() {
    the_message_alone_ends_the_claims(SUBJECT);
}

#[test]
fn executor_sh_stops_claiming_by_the_hint_alone() {
    the_hint_alone_ends_the_claims(EXECUTOR_SH);
}

#[test]
fn executor_py_stops_claiming_by_the_hint_alone() {
    the_hint_alone_ends_the_claims(EXECUTOR_PY);
}

#[test]
fn subject_stops_claiming_by_the_hint_alone() {
    the_hint_alone_ends_the_claims(SUBJECT);
}

#[test]
fn executor_sh_claims_again_after_another_unavailable() {
    another_unavailable_is_claimed_again(EXECUTOR_SH);
}

#[test]
fn executor_py_claims_again_after_another_unavailable() {
    another_unavailable_is_claimed_again(EXECUTOR_PY);
}

#[test]
fn subject_claims_again_after_another_unavailable() {
    another_unavailable_is_claimed_again(SUBJECT);
}

#[test]
fn executor_sh_claims_again_when_the_text_comes_with_another_reason() {
    the_text_with_another_reason_is_claimed_again(EXECUTOR_SH);
}

#[test]
fn executor_py_claims_again_when_the_text_comes_with_another_reason() {
    the_text_with_another_reason_is_claimed_again(EXECUTOR_PY);
}

#[test]
fn subject_claims_again_when_the_text_comes_with_another_reason() {
    the_text_with_another_reason_is_claimed_again(SUBJECT);
}

/// On SIGTERM `executor.py` sends `ReleaseRun` until it is answered, as any lease call, and this
/// door never answers: the test ends it.
#[test]
fn executor_py_sends_a_lease_call_again_that_a_stopped_door_refuses() {
    a_lease_call_a_stopped_door_refuses_is_sent_again(EXECUTOR_PY);
}

/// On SIGTERM the subject sends `ReleaseRun` once, and exits 0 though it is refused.
#[test]
fn subject_sends_a_lease_call_again_that_a_stopped_door_refuses() {
    let (door, running) = a_lease_call_a_stopped_door_refuses_is_sent_again(SUBJECT);
    running.stops();
    assert_eq!(door.sent("ReleaseRun"), 1);
}

#[test]
fn executor_py_stops_claiming_on_a_sigterm_a_finalizer_dropped() {
    a_dropped_stop_ends_the_claims(EXECUTOR_PY[0], Some("claiming"));
}

#[test]
fn subject_stops_claiming_on_a_sigterm_a_finalizer_dropped() {
    a_dropped_stop_ends_the_claims(SUBJECT[1], None);
}

#[test]
fn executor_py_releases_its_run_on_a_sigterm_a_finalizer_dropped() {
    a_dropped_stop_releases_the_run(EXECUTOR_PY[0], "in_turn");
}

/// `tests/kit/drop_in_a_step.py`, the code of a step whose work has its `Stopping` dropped. The
/// function then sends SIGTERM again in a `finally`, and tells the door it has cleaned up.
const DROP_IN_A_STEP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/drop_in_a_step.py");

/// `executor.py` runs [`DROP_IN_A_STEP`], doing what `mode` says, at a door that `answers`. Once
/// the `Stopping` is dropped, it exits 0 within 5 s of `what`, with the cleanup done, which the
/// later SIGTERM does not cut short, and the run given back.
fn a_step_drops_its_stop(answers: fn(&str) -> Option<String>, mode: &str, what: &str) -> Granting {
    let door = Granting::serve(answers);
    let command = [EXECUTOR_PY[0], "kit@v1", DROP_IN_A_STEP];
    let mut running = Running::start_with(&command, &door.url, &[("DROP_IN_A_STEP", mode)]);
    running.waits_for("dropped Stopping", || door.sent("Dropped") >= 1);
    running.exits_0(what);
    assert_eq!(door.sent("Cleaned"), 1, "the cleanup, after {what}");
    assert_eq!(door.sent("ReleaseRun"), 1, "the release, after {what}");
    door
}

/// A later SIGTERM ends a step whose first one's `Stopping` was dropped, and gives the run back,
/// though it reaches a thread other than the main one, which waits, and though the executor heard
/// of the drop only well after the first SIGTERM.
#[test]
fn executor_py_ends_a_step_at_a_sigterm_after_one_a_finalizer_dropped() {
    let what = "the dropped Stopping, the second SIGTERM 1 s later";
    a_step_drops_its_stop(begins, "term", what);
}

/// So does the step's deadline.
#[test]
fn executor_py_ends_a_step_at_its_deadline_after_a_sigterm_a_finalizer_dropped() {
    let what = "the dropped Stopping, the deadline 2 to 3 s later";
    a_step_drops_its_stop(begins_with_a_deadline, "sleep", what);
}

/// A step whose work returns after its `Stopping` was dropped: its next call is not sent, and the
/// run is given back.
#[test]
fn executor_py_releases_its_run_when_a_step_returns_after_its_stop_was_dropped() {
    let door = a_step_drops_its_stop(begins, "return", "the dropped Stopping");
    assert_eq!(door.sent("CompleteStep"), 0);
}

/// The same when a file object's `closed` dropped the `Stopping`, of which Python tells
/// `sys.unraisablehook` nothing.
#[test]
fn executor_py_releases_its_run_when_a_file_object_dropped_its_stop() {
    let door = a_step_drops_its_stop(begins, "closed", "the dropped Stopping");
    assert_eq!(door.sent("CompleteStep"), 0);
}

/// `tests/kit/step_in_finally.py`, the code of a step that SIGTERM stops, and of a step that the
/// function's `finally` then starts.
const STEP_IN_FINALLY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/step_in_finally.py");

/// `executor.py` runs [`STEP_IN_FINALLY`], with SIGTERM where `mode` says, at a door that
/// `answers`. It exits 0 within 5 s of `what`, and the run is given back: the step that the
/// `finally` starts is not begun.
fn a_finally_starts_a_step(answers: fn(&str) -> Option<String>, mode: &str, what: &str) {
    let door = Granting::serve(answers);
    let command = [EXECUTOR_PY[0], "kit@v1", STEP_IN_FINALLY];
    let mut running = Running::start_with(&command, &door.url, &[("STEP_IN_FINALLY", mode)]);
    running.waits_for("BeginStep", || door.sent("BeginStep") >= 1);
    running.exits_0(what);
    assert_eq!(door.sent("BeginStep"), 1, "the steps begun, after {what}");
    assert_eq!(door.sent("ReleaseRun"), 1, "the release, after {what}");
}

#[test]
fn executor_py_begins_no_step_that_a_finally_starts_after_a_sigterm() {
    a_finally_starts_a_step(begins, "work", "the step's BeginStep");
}

/// So too when SIGTERM comes as the step's work ends after its deadline.
#[test]
fn executor_py_begins_no_step_that_a_finally_starts_after_a_sigterm_past_the_deadline() {
    let what = "the step's BeginStep, the deadline 2 to 3 s later";
    a_finally_starts_a_step(begins_with_a_deadline, "ending", what);
}

/// A SIGTERM whose `Stopping` was dropped as an empty claim was read ends the claims, and a later
/// one, once the claims are over, has nothing left to stop.
#[test]
fn executor_py_exits_0_at_a_sigterm_after_its_claims_ended() {
    let door = Granting::serve(nothing_due);
    let command = ["python3", TERM_IN_FINALIZER, "--stopped", EXECUTOR_PY[0]];
    let mut running = Running::start(&command, &door.url);
    running.waits_for("claim", || door.sent("ClaimRun") >= 1);
    running.exits_0("its claim");
}

/// A SIGTERM whose `Stopping` was dropped as a granted claim was read still gives the run back,
/// though SIGTERM comes again as the release is sent.
#[test]
fn executor_py_releases_a_claim_read_as_its_stop_was_dropped() {
    let door = Granting::serve(releases);
    let command = ["python3", TERM_IN_FINALIZER, "--claimed", EXECUTOR_PY[0]];
    let mut running = Running::start(&command, &door.url);
    running.waits_for("claim", || door.sent("ClaimRun") >= 1);
    running.exits_0("its claim");
    assert_eq!(door.sent("ReleaseRun"), 1);
}

#[test]
fn subject_releases_its_run_on_a_sigterm_a_finalizer_dropped() {
    a_dropped_stop_releases_the_run(SUBJECT[1], "turn");
}

/// `tests/kit/term_after_main.py`, which sends the subject SIGTERM once its main() is done, and
/// makes a file as it does.
const TERM_AFTER_MAIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/term_after_main.py");

/// The subject's exit status, within 5 s, after `refusal` of its claim ends its main() and a
/// SIGTERM comes where `mode` says.
fn a_sigterm_once_main_is_done(refusal: OpError, mode: &str) -> ExitStatus {
    let door = Refusing::serve(refusal);
    let dir = tempfile::tempdir().unwrap();
    let sent = dir.path().join("sent");
    let command = [
        "python3",
        TERM_AFTER_MAIN,
        mode,
        sent.to_str().unwrap(),
        SUBJECT[1],
    ];
    let mut running = Running::start(&command, &door.url);
    running.waits_for("claim", || door.claims() >= 1);
    let status = running.exits_within(Duration::from_secs(5));
    let status = status.unwrap_or_else(|| panic!("subject.py still runs 5 s after SIGTERM {mode}"));
    assert!(sent.exists(), "subject.py was sent no SIGTERM {mode}");
    status
}

/// A drain ends the subject's claims, and its main() returns. A SIGTERM then, where `mode` says,
/// has nothing left to stop: the subject exits 0.
fn subject_exits_0_at_a_sigterm_after_a_drain(mode: &str) {
    let drain = unavailable("draining", None, Some("engine_stopping"));
    let status = a_sigterm_once_main_is_done(drain, mode);
    let what = format!("the drain's refusal, then SIGTERM {mode}");
    assert_eq!(status.code(), Some(0), "subject.py after {what}: {status}");
}

/// As main() returns, with main() still on the stack.
#[test]
fn subject_exits_0_at_a_sigterm_as_its_main_returns() {
    subject_exits_0_at_a_sigterm_after_a_drain("--returning");
}

/// In the module, after main() returned, where Python 3.9 and older can run a handler.
#[test]
fn subject_exits_0_at_a_sigterm_after_its_main_returned() {
    subject_exits_0_at_a_sigterm_after_a_drain("--returned");
}

/// From a finalizer, once Python, exiting, has put back each signal's default action.
#[test]
fn subject_exits_0_at_a_sigterm_as_python_exits() {
    subject_exits_0_at_a_sigterm_after_a_drain("--exiting");
}

/// A refusal other than the drain's ends main() by sys.exit(), with exit 1. A SIGTERM as main()
/// ends that way does not take its place: a Stopping that did would end it with exit 4, by
/// `term_after_main.py`.
#[test]
fn subject_keeps_its_exit_1_at_a_sigterm_as_a_refusal_ends_its_main() {
    let refusal = OpError {
        kind: ErrorKind::PermissionDenied,
        message: "the key lacks the scope".into(),
        hint: None,
        reason: None,
    };
    let status = a_sigterm_once_main_is_done(refusal, "--returning");
    let what = "a refusal, then SIGTERM --returning";
    assert_eq!(status.code(), Some(1), "subject.py after {what}: {status}");
}

/// `tests/kit/term_in_cleanup.py`, which sends `executor.py` SIGTERM as the cleanup of a step with
/// a deadline reaches a line, and checks what the run is given back with.
const TERM_IN_CLEANUP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/term_in_cleanup.py");

/// A SIGTERM whose handler raises before `line` of a step's cleanup, or with `--first` before its
/// first line, cuts the cleanup short. The run is still given back with the step timer stopped and
/// the code's SIGALRM handler back.
fn a_sigterm_in_a_steps_cleanup(line: &str) {
    let door = Granting::serve(begins_with_a_deadline);
    let command = ["python3", TERM_IN_CLEANUP, line, EXECUTOR_PY[0]];
    let mut running = Running::start(&command, &door.url);
    running.waits_for("BeginStep", || door.sent("BeginStep") >= 1);
    running.exits_0(&format!("the step's BeginStep, then SIGTERM before {line}"));
    assert_eq!(
        door.sent("ReleaseRun"),
        1,
        "the release, after SIGTERM before {line}"
    );
}

/// As the cleanup begins, before either of its calls, where Python 3.9 and older, or a trace
/// function, can run a handler.
#[test]
fn executor_py_gives_the_step_back_after_a_sigterm_as_its_cleanup_begins() {
    a_sigterm_in_a_steps_cleanup("--first");
}

/// Before the timer stops, where Python 3.9 and older, or a trace function, can run a handler.
#[test]
fn executor_py_stops_the_step_timer_after_a_sigterm_in_its_cleanup() {
    a_sigterm_in_a_steps_cleanup("signal.setitimer(signal.ITIMER_REAL, 0)");
}

/// After it, before SIGALRM's handler is given back, where any Python can.
#[test]
fn executor_py_gives_sigalrm_back_after_a_sigterm_in_a_steps_cleanup() {
    a_sigterm_in_a_steps_cleanup(
        "signal.signal(signal.SIGALRM, signal.SIG_DFL if held[0] is None else held[0])",
    );
}
