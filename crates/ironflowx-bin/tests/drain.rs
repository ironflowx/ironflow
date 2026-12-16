//! #99: each reference executor, and the kit's own subject, claims no more once a claim's refusal
//! says the engine is stopping (`#unavailable-drain`): by its reason, `engine_stopping`, or, from
//! an engine of 0.7.0 or earlier, which names no reason, by the text in its message or, from a
//! door that has stopped serving, in its hint. A door here answers every claim with one refusal:
//! the kit's `drain` scenario drains an engine of this build, which sends the reason and the text
//! together, so it cannot tell which of them a subject reads.

#[allow(dead_code)]
mod children;
#[path = "../../../vendor/foundation/crates/ironflowx-doors/tests/common/mod.rs"]
#[allow(dead_code)]
mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{KEY, Recording, serving};
use ironflowx_core::ErrorKind;
use ironflowx_proto::OpError;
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

/// A door that refuses every call with `refusal`, and one kit subject claiming from it.
struct Claiming {
    child: Child,
    door: Arc<Recording>,
    _runtime: tokio::runtime::Runtime,
}

impl Claiming {
    fn start(subject: &[&str], refusal: OpError) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (addr, door): (SocketAddr, _) = runtime.block_on(serving(Err(refusal)));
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
            .env("IRONFLOWX_URL", format!("http://{addr}"))
            .env("IRONFLOWX_KEY", KEY)
            .env("IRONFLOWX_FUNCTIONS", "kit@v1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Self {
            child: children::spawn(command).unwrap(),
            door,
            _runtime: runtime,
        }
    }

    /// How many claims the door has been sent.
    fn claims(&self) -> usize {
        let requests = self.door.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| r.starts_with("ClaimRunRequest"))
            .count()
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
}

impl Drop for Claiming {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The file a subject runs, for a failure's message.
fn name<'a>(subject: &[&'a str]) -> &'a str {
    let path = subject.last().expect("a subject");
    path.rsplit('/').next().expect("a name")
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
    let file = name(subject);
    let mut claiming = Claiming::start(subject, refusal.clone());
    let status = claiming.exits_within(Duration::from_secs(10));
    let status = status.unwrap_or_else(|| panic!("{file} still claims after {refusal:?}"));
    assert_eq!(status.code(), Some(0), "{file} after {refusal:?}");
    assert_eq!(claiming.claims(), 1, "{file} after {refusal:?}");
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

/// Any other `Unavailable`, with another reason too, is a pause: it claims again, until SIGTERM.
fn another_unavailable_is_claimed_again(subject: &[&str]) {
    let file = name(subject);
    let refusal = unavailable("the engine is unavailable", None, Some("future_code"));
    let mut claiming = Claiming::start(subject, refusal);
    // Each claims again within a second of a refusal.
    let status = claiming.exits_within(Duration::from_millis(3500));
    assert_eq!(status, None, "{file} stopped claiming");
    assert!(claiming.claims() >= 2, "{file}: {}", claiming.claims());
    kill_process(Pid::from_child(&claiming.child), Signal::TERM).unwrap();
    let status = claiming.exits_within(Duration::from_secs(5));
    assert_eq!(status.and_then(|s| s.code()), Some(0), "{file}");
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
