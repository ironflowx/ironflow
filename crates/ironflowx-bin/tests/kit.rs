//! The executor test kit: `ironflowx kit` against `tests/kit/subject.py`, which follows the
//! protocol, against the same subject with `--broken`, which breaks one rule per scenario, and
//! against each reference executor in `examples/`.

#[allow(dead_code)]
mod children;

use std::io::Read as _;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process, test_kill_process};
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

/// The status of `python3 <arguments>`, a Python executor and what runs it, after a SIGTERM once
/// it has sent its claim. The engine here never answers. It must exit within 5 s of the signal.
fn stopped_in_a_claim(arguments: &[&str]) -> ExitStatus {
    let engine = TcpListener::bind("127.0.0.1:0").unwrap();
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
    let mut child = children::spawn(command).unwrap();
    let (mut claim, _) = engine.accept().unwrap();
    assert_ne!(claim.read(&mut [0; 1024]).unwrap(), 0);
    // It has sent its claim, so its SIGTERM handler is set. 300 ms usually lets it begin to wait
    // for the answer, which the lost-wake tests need, but no event shows that it has begun.
    std::thread::sleep(Duration::from_millis(300));
    kill_process(Pid::from_child(&child), Signal::TERM).unwrap();
    let late = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > late {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{arguments:?} did not exit within 5 s of SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// SIGTERM can land just before the claim's wait begins, and interrupt nothing. A Python executor
/// that only raises from its handler then exits when the claim is answered, up to 20 seconds late.
/// `lost_wake.py` makes that certain.
fn a_sigterm_that_interrupts_nothing_still_ends_the_claim(executor: &str) {
    let lost_wake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/kit/lost_wake.py");
    let status = stopped_in_a_claim(&[lost_wake, executor]);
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
    let status = stopped_in_a_claim(&[slow_exit, SUBJECT]);
    assert_eq!(status.code(), Some(0), "{status}");
    let status = stopped_in_a_claim(&[slow_exit, SUBJECT, "--broken"]);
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

/// A subject is the leader of its own process group, so a signal to the kit's does not reach
/// it: the kit ends it.
#[test]
fn a_signal_to_the_kit_ends_its_subject_too() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    // A subject that says which process it is, then never claims.
    let subject = r#"echo $$ >"$0.tmp" && mv "$0.tmp" "$0" && exec sleep 600"#;
    // Its output goes to files: a subject that outlived the kit would hold a pipe open.
    let (out, err) = (dir.path().join("out"), dir.path().join("err"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_ironflowx"));
    command
        .args(["kit", "--", "sh", "-c", subject])
        .arg(&pid_file)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&out).unwrap())
        .stderr(std::fs::File::create(&err).unwrap());
    let mut kit = children::spawn(command).unwrap();
    let late = Instant::now() + Duration::from_secs(10);
    let subject = loop {
        if let Ok(pid) = std::fs::read_to_string(&pid_file) {
            break Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
        }
        assert!(Instant::now() < late, "the subject did not start");
        std::thread::sleep(Duration::from_millis(10));
    };
    kill_process(Pid::from_child(&kit), Signal::TERM).unwrap();
    let status = kit.wait().unwrap();
    let outlived = test_kill_process(subject).is_ok();
    if outlived {
        kill_process(subject, Signal::KILL).unwrap();
    }
    assert!(!outlived, "the subject outlived the kit");
    let stderr = std::fs::read_to_string(&err).unwrap();
    assert_eq!(status.code(), Some(8), "{stderr}");
    let envelope: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    let message = "a signal stopped the kit before every scenario ran";
    assert_eq!(envelope["message"], message, "{stderr}");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "");
}
