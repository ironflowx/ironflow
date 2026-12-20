//! Runs, their journals, fork and relabel, with the writer killed. `examples/executor.py`, the real
//! reference executor, performs `steps.py`, whose steps write their work to a file outside the
//! engine; the fork and relabel cases drive the protocol from the parent.
// Each request ends in `..Default::default()`, so a field a later foundation adds takes its
// default (D132); some requests have no other field.
#![allow(clippy::needless_update)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ironflowx_core::{ErrorKind, FaultPoint, Lease, RunId, Scope, Secret};
use ironflowx_operations::generate_seed;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, ClaimRunRequest, Client, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, ForkRunRequest, ForkRunResponse,
    ForkSource, GetRunJournalRequest, GetRunRequest, JournalEntry, JournalKind, ListRunsRequest,
    OpError, Operations as _, PutFunctionRequest, RelabelRunRequest, Run, RunStatus, RunSummary,
    StartRunRequest,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::claim::claim_after_fold;
use super::process::Output;
use super::{Process, call, children, expect_answer, process};

const EXECUTOR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/executor.py");
const STEPS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/server_crash/steps.py");
pub(super) const FUNCTION: &str = "crash";
const NAMES: [&str; 3] = ["reserve", "pay", "notify"];
const RUNS: usize = 4;
/// Each run appends at least eight records: its claim, three begins, three outcomes and its end.
const RECORDS: u64 = 8 * RUNS as u64;
/// The executor's lease, the shortest: a run its killed executor held is claimable 10 s after the
/// next open (RUN-18).
const LEASE: &str = "10";
pub(super) const WAIT: Duration = Duration::from_secs(15);
/// Each writer point a record crosses, in order. A submitter is answered after `after-fsync`.
pub(super) const POINTS: [FaultPoint; 4] = [
    FaultPoint::BeforeAppend,
    FaultPoint::AfterFsync,
    FaultPoint::AfterAck,
    FaultPoint::MidFold,
];

/// A seeded data directory.
pub(super) struct Data {
    pub(super) dir: TempDir,
    pub(super) seed: Secret,
    pub(super) auth: Call,
}

impl Data {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (_, seed) = generate_seed();
        process::write_seed(&dir.path().join("seed"), &seed);
        let auth = call(&seed);
        Self { dir, seed, auth }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn seed_file(&self) -> PathBuf {
        self.dir.path().join("seed")
    }

    pub(super) fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    pub(super) fn serve(&self, point: Option<(FaultPoint, u64)>) -> Process {
        Process::serve(&self.root(), Some(&self.seed_file()), point)
    }

    /// Deletes the read store, which the next open rebuilds from the log.
    pub(super) fn drop_read_store(&self) {
        let mut stores = 0;
        for ledger in fs::read_dir(self.root().join("ledgers")).unwrap() {
            let ledger = ledger.unwrap().path();
            for suffix in ["", "-wal", "-shm"] {
                match fs::remove_file(ledger.join(format!("read.db{suffix}"))) {
                    Ok(()) => stores += usize::from(suffix.is_empty()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => panic!("cannot delete read.db{suffix}: {e}"),
                }
            }
        }
        assert_eq!(stores, 1, "one read store was deleted");
    }
}

/// Reference executors, killed when dropped; their logs go to stderr if the test is failing.
pub(super) struct Executors(Vec<Child>, Vec<PathBuf>);

impl Executors {
    fn start(data: &Data, url: &str, key: &Secret, round: usize) -> Self {
        Self::performing(STEPS, data, url, key, round)
    }

    /// Two executors that perform `script` as the function's code.
    pub(super) fn performing(
        script: &str,
        data: &Data,
        url: &str,
        key: &Secret,
        round: usize,
    ) -> Self {
        let logs: Vec<_> = (0..2)
            .map(|n| data.dir.path().join(format!("executor-{round}-{n}.log")))
            .collect();
        let spawn = |log: &PathBuf| {
            let log = fs::File::create(log).unwrap();
            let mut command = Command::new("python3");
            command
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("IRONFLOWX_URL", url)
                .env("IRONFLOWX_KEY", key.expose())
                .env("CRASH_WORK", data.work())
                .arg("-I")
                .arg(EXECUTOR)
                .arg(format!("{FUNCTION}@v1"))
                .arg(script)
                .arg(LEASE)
                .stdin(Stdio::null())
                .stdout(log.try_clone().unwrap())
                .stderr(log);
            children::spawn(command).expect("spawn python3 with the reference executor")
        };
        Self(logs.iter().map(spawn).collect(), logs)
    }
}

impl Drop for Executors {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
        if std::thread::panicking() {
            for log in &self.1 {
                let text = fs::read_to_string(log).unwrap_or_default();
                eprintln!("{}:\n{text}", log.display());
            }
        }
    }
}

pub(super) fn step_output(position: u32) -> Vec<u8> {
    format!("{{\"step\": {position}}}").into_bytes()
}

fn input(tag: &str) -> Value {
    json!({ "tag": tag })
}

async fn put(client: &Client, auth: &Call) {
    let request = PutFunctionRequest {
        name: FUNCTION.into(),
        code: "v1".into(),
        ..Default::default()
    };
    expect_answer(client.put_function(auth, request).await, "put");
}

async fn start(client: &Client, auth: &Call, tag: &str) -> RunId {
    let request = StartRunRequest {
        function: FUNCTION.into(),
        input: Some(input(tag).to_string().into_bytes()),
        ..Default::default()
    };
    expect_answer(client.start_run(auth, request).await, "start").run_id
}

pub(super) async fn get_run(client: &Client, auth: &Call, run: RunId) -> Run {
    let request = GetRunRequest {
        run_id: run.to_string(),
        ..Default::default()
    };
    expect_answer(client.get_run(auth, request).await, "get run")
}

async fn runs(client: &Client, auth: &Call, status: Option<RunStatus>) -> Vec<RunSummary> {
    let request = ListRunsRequest {
        function: Some(FUNCTION.into()),
        status,
        limit: NonZeroU32::new(200),
        ..Default::default()
    };
    let page = expect_answer(client.list_runs(auth, request).await, "list runs");
    assert!(page.next.is_none(), "every run fits one page");
    page.runs
}

/// A run's whole journal, page by page through `next`, numbered densely from 1 and well formed
/// (OPR-2).
pub(super) async fn journal(client: &Client, auth: &Call, run: RunId) -> Vec<JournalEntry> {
    let mut entries = Vec::new();
    let mut cursor = None;
    loop {
        let request = GetRunJournalRequest {
            run_id: run.to_string(),
            // At most 4 entries a page, so that most journals here span several, each `next`
            // followed.
            limit: NonZeroU32::new(4),
            cursor,
            ..Default::default()
        };
        let page = expect_answer(client.get_run_journal(auth, request).await, "journal");
        assert!(
            !page.entries.is_empty() || page.next.is_none(),
            "{run}: an empty page with a next"
        );
        // As each page comes, so that a page repeated with its cursor fails at once.
        for entry in page.entries {
            assert_eq!(
                entry.number as usize,
                entries.len() + 1,
                "{run}: journal numbers are dense from 1"
            );
            entries.push(entry);
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    well_formed(&entries, run);
    entries
}

/// One creation, first; carried steps from 1 right after a fork's; a begin only once the step
/// before has its outcome; an outcome only for a step begun and without one, by the execution that
/// began it, but for a sleep's, which a later one is told; a retried step or body ends the
/// execution; nothing after the end but a fork of the run.
fn well_formed(journal: &[JournalEntry], run: RunId) {
    let mut kinds = journal.iter().map(|entry| &entry.kind);
    assert!(
        matches!(
            kinds.next(),
            Some(JournalKind::Created { .. } | JournalKind::ForkFrom { .. })
        ),
        "{run}: the journal begins with the run's creation"
    );
    // The step last begun, and by which execution; the last execution, and whether it holds the
    // run.
    let (mut recorded, mut begun, mut last, mut holds) = (0, (0, 0), 0, false);
    let (mut asleep, mut ended) = (None, false);
    for kind in kinds {
        // A fork of an ended run is the one entry it gains after its end (RUN-2 extended).
        assert!(
            !ended || matches!(kind, JournalKind::ForkTo { .. }),
            "{run}: {kind:?} after the end"
        );
        match kind {
            JournalKind::Created { .. } | JournalKind::ForkFrom { .. } => {
                panic!("{run}: a second creation")
            }
            JournalKind::Carried { position, .. } => {
                assert!(*position == recorded + 1 && begun.0 == 0, "{run}: {kind:?}");
                recorded = *position;
            }
            JournalKind::Claimed { execution, .. } => {
                assert_eq!(
                    *execution,
                    last + 1,
                    "{run}: claims number executions from 1"
                );
                (last, holds) = (*execution, true);
            }
            JournalKind::Released { execution, .. }
            | JournalKind::Relabelled {
                execution: Some(execution),
                ..
            } => {
                assert!(holds && *execution == last, "{run}: {kind:?}");
                holds = false;
            }
            // Only a later execution begins an open step again.
            JournalKind::StepBegan {
                position,
                execution,
                sleep_until,
                ..
            } => {
                assert_eq!(asleep, None, "{run}: {kind:?} of an open sleep");
                asleep = sleep_until.map(|_| *position);
                assert!(
                    *position == recorded + 1
                        && holds
                        && *execution == last
                        && begun != (*position, last),
                    "{run}: {kind:?}"
                );
                begun = (*position, last);
            }
            JournalKind::StepCompleted {
                position,
                execution,
                ..
            } => {
                assert!(
                    holds
                        && *execution == last
                        && ((*position, *execution) == begun || asleep == Some(*position))
                        && *position == recorded + 1,
                    "{run}: {kind:?}"
                );
                (recorded, asleep) = (*position, None);
            }
            JournalKind::StepFailed {
                position,
                execution,
                due_at,
                ..
            } => {
                assert!(
                    holds
                        && (*position, *execution) == begun
                        && *execution == last
                        && *position == recorded + 1
                        && asleep.is_none(),
                    "{run}: {kind:?}"
                );
                match due_at {
                    Some(_) => holds = false,
                    None => recorded = *position,
                }
            }
            JournalKind::BodyFailed { execution, .. } => {
                assert!(holds && *execution == last, "{run}: {kind:?}");
                holds = false;
            }
            JournalKind::Completed { .. } | JournalKind::Failed { .. } => ended = true,
            _ => {}
        }
    }
}

async fn journals(
    client: &Client,
    auth: &Call,
    runs: &BTreeMap<String, RunId>,
) -> BTreeMap<String, Vec<JournalEntry>> {
    let mut journals = BTreeMap::new();
    for (tag, &run) in runs {
        journals.insert(tag.clone(), journal(client, auth, run).await);
    }
    journals
}

/// Waits until the read store holds every write acknowledged so far, then claims a due run of the
/// pair `code`, if there is one, with no wait of its own. A claim reads the store as it is, and a
/// start can answer before its run is folded (#100).
async fn claim(client: &Client, auth: &Call, code: &str) -> Option<Lease> {
    let request = ClaimRunRequest {
        functions: vec![format!("{FUNCTION}@{code}")],
        lease_seconds: Some(900),
        wait_seconds: Some(0),
        ..Default::default()
    };
    let claim = claim_after_fold(client, auth, None, auth, request).await;
    expect_answer(claim, "claim").map(|claim| claim.lease)
}

async fn begin(
    client: &Client,
    auth: &Call,
    lease: Lease,
    position: u32,
) -> Result<BeginStepResponse, OpError> {
    let request = BeginStepRequest {
        lease: lease.to_string(),
        position,
        name: NAMES[position as usize - 1].into(),
        ..Default::default()
    };
    client.begin_step(auth, request).await
}

/// Begins a step that has no outcome and records its output.
async fn step(client: &Client, auth: &Call, lease: Lease, position: u32) {
    let begun = expect_answer(begin(client, auth, lease, position).await, "begin");
    assert!(matches!(begun, BeginStepResponse::Run { .. }), "{begun:?}");
    let done = expect_answer(
        complete(client, auth, lease, position).await,
        "complete step",
    );
    assert_eq!(
        done,
        CompleteStepResponse::Completed {
            output: step_output(position)
        }
    );
}

async fn complete(
    client: &Client,
    auth: &Call,
    lease: Lease,
    position: u32,
) -> Result<CompleteStepResponse, OpError> {
    let request = CompleteStepRequest {
        lease: lease.to_string(),
        position,
        output: Some(step_output(position)),
        ..Default::default()
    };
    client.complete_step(auth, request).await
}

async fn finish(client: &Client, auth: &Call, lease: Lease, tag: &str) {
    let request = CompleteRunRequest {
        lease: lease.to_string(),
        steps: 3,
        output: Some(json!({ "tag": tag, "done": true }).to_string().into_bytes()),
        ..Default::default()
    };
    expect_answer(client.complete_run(auth, request).await, "complete run");
}

/// The run a journal adds up to against `GetRun` (OPR-1), by foundation's `replay` rules, in
/// every field but the lease's deadline, which a renewal moves and no entry holds.
pub(super) fn replays(journal: &[JournalEntry], run: &Run) {
    let mut code = None;
    let mut status = RunStatus::Queued;
    let (mut execution, mut steps, mut open) = (0, 0, None);
    let (mut output, mut forked_from, mut created_at, mut ended_at) = (None, None, None, None);
    let (mut input, mut created_by, mut due_at, mut lost_leases) = (None, None, None, 0);
    let (mut error, mut body_failures) = (None, 0);
    let (mut deadline, mut step_deadline) = (None, None);
    for entry in journal {
        // A begin's counts until the next entry that moves the run.
        if !matches!(
            entry.kind,
            JournalKind::ForkTo { .. }
                | JournalKind::Relabelled {
                    execution: None,
                    ..
                }
        ) {
            step_deadline = None;
        }
        match &entry.kind {
            JournalKind::Created {
                code: c,
                input: i,
                deadline: d,
                ..
            } => {
                code = Some(c.clone());
                (input, deadline) = (i.clone(), *d);
                (created_at, created_by, due_at) =
                    (Some(entry.at), Some(&entry.by), Some(entry.at));
            }
            JournalKind::ForkFrom {
                code: c,
                source,
                input: i,
                deadline: d,
                ..
            } => {
                code = Some(c.clone());
                (input, deadline) = (i.clone(), *d);
                forked_from = Some(*source);
                (created_at, created_by, due_at) =
                    (Some(entry.at), Some(&entry.by), Some(entry.at));
            }
            JournalKind::Carried { position, .. } => steps = steps.max(*position),
            JournalKind::StepBegan {
                position,
                name,
                deadline: d,
                ..
            } => {
                steps = steps.max(*position);
                (open, step_deadline) = (Some(name.clone()), *d);
            }
            JournalKind::Claimed {
                execution: e,
                lost_leases: lost,
                ..
            } => {
                (execution, status, due_at) = (*e, RunStatus::Running, None);
                lost_leases = lost.unwrap_or(lost_leases);
            }
            JournalKind::Released { due_at: due, .. } => {
                (status, due_at) = (RunStatus::Queued, Some(*due));
            }
            JournalKind::Relabelled { to, execution, .. } => {
                (code, lost_leases) = (Some(to.clone()), 0);
                if execution.is_some() {
                    (status, due_at) = (RunStatus::Queued, Some(entry.at));
                }
            }
            JournalKind::Completed { output: o, .. } => {
                output = Some(o.clone());
                status = RunStatus::Completed;
                ended_at = Some(entry.at);
            }
            JournalKind::StepCompleted { .. } => (open, lost_leases) = (None, 0),
            JournalKind::ForkTo { .. } => {}
            JournalKind::StepFailed {
                error: e,
                due_at: due,
                ..
            } => {
                (error, lost_leases) = (Some(e.clone()), 0);
                match due {
                    // A retried step stays open.
                    Some(_) => (status, due_at) = (RunStatus::Queued, *due),
                    None => open = None,
                }
            }
            JournalKind::BodyFailed {
                error: e,
                due_at: due,
                ..
            } => {
                (error, lost_leases) = (Some(e.clone()), 0);
                (status, due_at) = (RunStatus::Queued, Some(*due));
                body_failures += 1;
            }
            JournalKind::Failed {
                error: e,
                lost_leases: lost,
                body_failures: failures,
                ..
            } => {
                // An executor's report ends its losing streak; the engine's own failures do not.
                let engines = ["step_order", "too_many_steps", "run_timed_out"];
                let code = e.code.as_deref().and_then(|c| c.strip_prefix("ironflowx."));
                if !code.is_some_and(|code| engines.contains(&code)) {
                    lost_leases = 0;
                }
                lost_leases = lost.unwrap_or(lost_leases);
                (error, body_failures) = (Some(e.clone()), *failures);
                (status, due_at, ended_at) = (RunStatus::Failed, None, Some(entry.at));
            }
        }
    }
    assert_eq!(
        (
            code.as_deref(),
            status,
            execution,
            steps,
            open.as_deref(),
            input.as_ref(),
            output.as_ref(),
            forked_from,
            created_at,
            ended_at
        ),
        (
            Some(run.code.as_str()),
            run.status,
            run.execution,
            run.steps,
            run.step.as_deref(),
            run.input.as_ref(),
            run.output.as_ref(),
            run.forked_from,
            Some(run.created_at),
            run.ended_at
        ),
        "the journal of {} replays to its run",
        run.run_id
    );
    assert_eq!(
        (created_by, due_at, lost_leases),
        (Some(&run.created_by), run.due_at, run.lost_leases),
        "the journal of {} replays to its run's attribution, due time and lost leases",
        run.run_id
    );
    assert_eq!(
        (error.as_ref(), body_failures, deadline, step_deadline),
        (
            run.error.as_ref(),
            run.body_failures,
            run.deadline,
            run.step_deadline
        ),
        "the journal of {} replays to its run's error, body failures and deadlines",
        run.run_id
    );
    assert_eq!(
        run.journal_length,
        journal.last().map_or(0, |entry| entry.number),
        "the journal length of {} is its last entry's number",
        run.run_id
    );
}

/// A finished run: complete, each of its three steps recorded once and in order, its output the
/// function's, and its journal replaying to it.
fn finished(journal: &[JournalEntry], run: &Run, tag: &str) {
    assert_eq!(run.status, RunStatus::Completed, "{tag} finished");
    let output: Value = serde_json::from_slice(run.output.as_deref().unwrap()).unwrap();
    assert_eq!(output, json!({ "tag": tag, "done": true }), "{tag} output");
    let recorded: Vec<u32> = journal
        .iter()
        .filter_map(|entry| match &entry.kind {
            JournalKind::StepCompleted {
                position, output, ..
            }
            | JournalKind::Carried {
                position,
                output: Some(output),
                ..
            } => {
                assert!(*output == step_output(*position), "{tag} step {position}");
                Some(*position)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        recorded,
        [1, 2, 3],
        "{tag}: each step is recorded once, in order"
    );
    replays(journal, run);
}

/// A run's tag and a step's position.
type StepKey = (String, u32);

/// The work the function's steps did, by run tag and position, and the steps whose outcome the
/// engine told the code.
fn work(path: &Path) -> (BTreeMap<StepKey, usize>, BTreeSet<StepKey>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => panic!("cannot read the work file: {e}"),
    };
    let (mut counts, mut told) = (BTreeMap::new(), BTreeSet::new());
    for line in text.lines() {
        let (tag, rest) = line.split_once(' ').expect("a work line");
        let (position, marker) = rest
            .split_once(' ')
            .map_or((rest, None), |(p, m)| (p, Some(m)));
        let key = (tag.to_owned(), position.parse().expect("a step position"));
        match marker {
            None => {
                // RUN-17: an outcome the code was told is never worked again.
                assert!(
                    !told.contains(&key),
                    "{key:?} ran after its outcome was told"
                );
                *counts.entry(key).or_default() += 1;
            }
            Some("told") => _ = told.insert(key),
            Some(other) => panic!("a work line's marker: {other}"),
        }
    }
    (counts, told)
}

async fn all_completed(client: &Client, auth: &Call) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while runs(client, auth, Some(RunStatus::Completed)).await.len() < RUNS {
        assert!(Instant::now() < deadline, "every run finishes");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A call that reached the writer, whose host died under it: its outcome is unknown, never
/// `unavailable`, which would say a retry is safe.
fn lost<T: std::fmt::Debug>(reply: Result<T, OpError>) {
    let kind = reply.expect_err("no answer from a killed host").kind;
    assert_eq!(kind, ErrorKind::Unknown);
}

/// SRV-11: a CLI call that reached the writer, whose host died under it, exits 6, the code of
/// `unknown`, which its final stderr line, the refusal envelope, names.
fn cli_lost(status: ExitStatus, output: &Output) {
    let last = output
        .stderr
        .split(|&b| b == b'\n')
        .rfind(|l| !l.is_empty());
    let envelope: Value = serde_json::from_slice(last.expect("a refusal envelope")).unwrap();
    assert!(envelope["code"] == "unknown", "{envelope}");
    let code = ErrorKind::Unknown.exit_code();
    assert_eq!(status.code(), Some(code.into()), "{envelope}");
}

/// Four runs under two executors, killed at a seeded writer crossing, with the read store deleted
/// at a seeded half of restarts, then finished by two new executors.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn executor_random_kill() {
    let (seed, mixed) = super::seeded();
    let point = POINTS[(mixed % 4) as usize];
    let crossing = 1 + (mixed >> 8) % RECORDS;
    let rebuild = (mixed >> 32) & 1 == 1;
    use std::io::Write as _;
    writeln!(
        std::io::stderr(),
        "SERVER_CRASH_SEED={seed} ci/server-crash.sh executor_random_kill ({}, crossing {crossing}, rebuild {rebuild})",
        point.name()
    ).expect("print replay seed");
    let data = Data::new();
    let auth = &data.auth;
    let mut host = data.serve(None);
    let client = host.ready().await;
    put(&client, auth).await;
    let request = CreateKeyRequest {
        scopes: [Scope::Execute].into(),
        ..Default::default()
    };
    let execute = expect_answer(client.create_key(auth, request).await, "an executor's key").key;
    let mut started = BTreeMap::new();
    for n in 0..RUNS {
        let tag = format!("r{n}");
        let run = start(&client, auth, &tag).await;
        started.insert(tag, run);
    }
    host.stop().check_secrets([&data.seed, &execute]);

    // Only the executors append from here, so the crossing falls within their work.
    let mut host = data.serve(Some((point, crossing)));
    let observer = host.ready().await;
    let executors = Executors::start(&data, &host.url(), &execute, 0);
    // Two Python startups and up to 32 records in a row, on a shared runner.
    host.at_within(point, Duration::from_secs(60));
    // Before the parked record's head is published, a read does not wait for its fold.
    let live = if matches!(point, FaultPoint::BeforeAppend | FaultPoint::AfterFsync) {
        Some(journals(&observer, auth, &started).await)
    } else {
        None
    };
    host.kill().check_secrets([&data.seed, &execute]);
    drop(executors);
    let (_, told) = work(&data.work());
    if rebuild {
        data.drop_read_store();
    }

    let mut host = data.serve(None);
    let observer = host.ready().await;
    let reopened = journals(&observer, auth, &started).await;
    if let Some(live) = live {
        for (tag, journal) in &live {
            assert!(
                reopened[tag].starts_with(journal),
                "{tag}: every entry read before the kill survives it"
            );
        }
    }
    for (tag, &run) in &started {
        replays(&reopened[tag], &get_run(&observer, auth, run).await);
    }
    // An outcome the engine told an executor before the kill is still recorded.
    for (tag, position) in &told {
        assert!(
            reopened[tag].iter().any(|entry| matches!(entry.kind,
                JournalKind::StepCompleted { position: p, .. } if p == *position)),
            "{tag}: step {position}'s acknowledged outcome survives the kill"
        );
    }
    let (before, _) = work(&data.work());
    let executors = Executors::start(&data, &host.url(), &execute, 1);
    all_completed(&observer, auth).await;
    // Kept until the checks end, so a failing one prints their logs.
    let (after, _) = work(&data.work());

    for (tag, &run) in &started {
        let journal = journal(&observer, auth, run).await;
        assert!(
            journal.starts_with(&reopened[tag]),
            "{tag}: no entry changed or went (OPR-2)"
        );
        for entry in &reopened[tag] {
            if let JournalKind::StepCompleted { position, .. } = entry.kind {
                let key = (tag.clone(), position);
                assert_eq!(
                    after.get(&key),
                    before.get(&key),
                    "{tag}: step {position}, recorded before the restart, ran again"
                );
            }
        }
        for position in 1..=3 {
            let ran = after.get(&(tag.clone(), position)).copied().unwrap_or(0);
            assert!(
                (1..=2).contains(&ran),
                "{tag}: step {position} ran {ran} times; a kill repeats an open step at most once"
            );
        }
        finished(&journal, &get_run(&observer, auth, run).await, tag);
    }
    drop(executors);
    host.stop().check_secrets([&data.seed, &execute]);
}

/// Step 1's outcome reported with the writer killed at each point, `read.db` kept or deleted:
/// afterwards it is absent and
/// the step runs again, or recorded, and the step never runs again; an acknowledged outcome is
/// always recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_outcome_whole_or_none() {
    for (point, rebuild) in POINTS.into_iter().flat_map(|p| [(p, false), (p, true)]) {
        let data = Data::new();
        let auth = &data.auth;
        let mut host = data.serve(None);
        let client = host.ready().await;
        put(&client, auth).await;
        let run = start(&client, auth, "outcome").await;
        let lease = claim(&client, auth, "v1").await.expect("the run is due");
        let begun = expect_answer(begin(&client, auth, lease, 1).await, "begin");
        assert!(matches!(begun, BeginStepResponse::Run { .. }));
        let open = journal(&client, auth, run).await;
        host.stop().check_secrets([&data.seed]);

        let mut host = data.serve(Some((point, 1)));
        host.ready().await;
        let reporter = Client::new(&host.url()).unwrap().with_timeout(WAIT);
        let report_auth = call(&data.seed);
        let report = tokio::spawn(async move { complete(&reporter, &report_auth, lease, 1).await });
        host.at(point);
        let acknowledged = matches!(point, FaultPoint::AfterAck | FaultPoint::MidFold);
        let reply = if acknowledged {
            let reply = report.await.unwrap();
            host.kill().check_secrets([&data.seed]);
            reply
        } else {
            host.kill().check_secrets([&data.seed]);
            report.await.unwrap()
        };
        if rebuild {
            data.drop_read_store();
        }

        let mut host = data.serve(None);
        let client = host.ready().await;
        let after = journal(&client, auth, run).await;
        replays(&after, &get_run(&client, auth, run).await);
        let again = expect_answer(begin(&client, auth, lease, 1).await, "begin again");
        let recorded = CompleteStepResponse::Completed {
            output: step_output(1),
        };
        if point == FaultPoint::BeforeAppend {
            lost(reply);
            assert_eq!(after, open, "the outcome is absent");
            assert!(matches!(again, BeginStepResponse::Run { .. }), "{again:?}");
            let done = expect_answer(complete(&client, auth, lease, 1).await, "complete step");
            assert_eq!(done, recorded);
        } else {
            if acknowledged {
                assert_eq!(expect_answer(reply, "the acknowledged outcome"), recorded);
            } else {
                lost(reply);
            }
            let [kept @ .., last] = after.as_slice() else {
                panic!("an empty journal");
            };
            assert_eq!(kept, open, "{}", point.name());
            let expected = JournalKind::StepCompleted {
                execution: 1,
                position: 1,
                output: step_output(1),
            };
            assert_eq!(
                last.kind,
                expected,
                "{}: the outcome is recorded",
                point.name()
            );
            assert_eq!(
                again,
                BeginStepResponse::Completed {
                    output: step_output(1)
                },
                "{}: the recorded step does not run again",
                point.name()
            );
        }
        step(&client, auth, lease, 2).await;
        step(&client, auth, lease, 3).await;
        finish(&client, auth, lease, "outcome").await;
        let done = journal(&client, auth, run).await;
        assert!(done.starts_with(&after), "{}", point.name());
        finished(&done, &get_run(&client, auth, run).await, "outcome");
        host.stop().check_secrets([&data.seed]);
    }
}

/// A running run with step 1 recorded, relabelled from `v1` to `v2` with the writer killed at each
/// point: afterwards it has its old label and its execution, or the new label and none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relabel_whole_or_none() {
    for point in POINTS {
        let data = Data::new();
        let auth = &data.auth;
        let mut host = data.serve(None);
        let client = host.ready().await;
        put(&client, auth).await;
        let run = start(&client, auth, "relabel").await;
        let lease = claim(&client, auth, "v1").await.expect("the run is due");
        step(&client, auth, lease, 1).await;
        let held = get_run(&client, auth, run).await;
        let held_journal = journal(&client, auth, run).await;
        host.stop().check_secrets([&data.seed]);

        let mut host = data.serve(Some((point, 1)));
        host.ready().await;
        let relabeller = Client::new(&host.url()).unwrap().with_timeout(WAIT);
        let relabel_auth = call(&data.seed);
        let relabel = tokio::spawn(async move {
            let request = RelabelRunRequest {
                run_id: run.to_string(),
                code: "v2".into(),
                ..Default::default()
            };
            relabeller.relabel_run(&relabel_auth, request).await
        });
        host.at(point);
        let acknowledged = matches!(point, FaultPoint::AfterAck | FaultPoint::MidFold);
        let reply = if acknowledged {
            let reply = relabel.await.unwrap();
            host.kill().check_secrets([&data.seed]);
            reply
        } else {
            host.kill().check_secrets([&data.seed]);
            relabel.await.unwrap()
        };

        let mut host = data.serve(None);
        let client = host.ready().await;
        let after = get_run(&client, auth, run).await;
        let after_journal = journal(&client, auth, run).await;
        replays(&after_journal, &after);
        let lease = if point == FaultPoint::BeforeAppend {
            lost(reply);
            assert_eq!(after, held, "{}: the run is as it was", point.name());
            assert_eq!(after_journal, held_journal, "{}", point.name());
            lease
        } else {
            if acknowledged {
                let answer = expect_answer(reply, "the acknowledged relabel");
                assert!(answer.changed && answer.run == after, "{}", point.name());
            } else {
                lost(reply);
            }
            assert_eq!(
                (after.code.as_str(), after.status, after.lease_until),
                ("v2", RunStatus::Queued, None),
                "{}: the new label and no execution",
                point.name()
            );
            let [kept @ .., last] = after_journal.as_slice() else {
                panic!("an empty journal");
            };
            assert_eq!(kept, held_journal, "{}", point.name());
            assert!(
                matches!(&last.kind, JournalKind::Relabelled { from, to, execution: Some(1) }
                    if from == "v1" && to == "v2"),
                "{}: {last:?}",
                point.name()
            );
            // The execution the relabel ended changes nothing, and the old pair takes nothing.
            let refused = begin(&client, auth, lease, 2).await.map_err(|e| e.kind);
            assert_eq!(refused, Err(ErrorKind::Conflict), "{}", point.name());
            assert_eq!(get_run(&client, auth, run).await, after, "{}", point.name());
            assert_eq!(journal(&client, auth, run).await, after_journal);
            assert!(claim(&client, auth, "v1").await.is_none());
            let lease = claim(&client, auth, "v2")
                .await
                .expect("the new pair takes it");
            let replayed = expect_answer(begin(&client, auth, lease, 1).await, "replay");
            assert_eq!(
                replayed,
                BeginStepResponse::Completed {
                    output: step_output(1)
                },
                "{}: the recorded step does not run again",
                point.name()
            );
            lease
        };
        step(&client, auth, lease, 2).await;
        step(&client, auth, lease, 3).await;
        finish(&client, auth, lease, "relabel").await;
        let done = get_run(&client, auth, run).await;
        let done_journal = journal(&client, auth, run).await;
        assert!(done_journal.starts_with(&after_journal), "{}", point.name());
        finished(&done_journal, &done, "relabel");
        host.stop().check_secrets([&data.seed]);
    }
}

/// `fork_whole_or_none`'s fork sent directly, with its idempotency key.
async fn keyed_fork(client: &Client, auth: &Call, source: RunId) -> ForkRunResponse {
    let request = ForkRunRequest {
        run_id: source.to_string(),
        from_step: 3,
        idempotency_key: Some(FORK_KEY.into()),
        ..Default::default()
    };
    expect_answer(client.fork_run(auth, request).await, "keyed fork")
}

/// The idempotency key of `fork_whole_or_none`'s fork.
const FORK_KEY: &str = "crash-fork";

/// A completed run forked from step 3 through the CLI, with the writer killed at each point:
/// afterwards the fork does not exist, or exists whole and finishes. The same fork sent again
/// after the restart, keyed alike, makes the fork when none exists and otherwise answers the run
/// the first one made, appending nothing (foundation#329).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_whole_or_none() {
    for point in POINTS {
        let data = Data::new();
        let auth = &data.auth;
        let mut host = data.serve(None);
        let client = host.ready().await;
        put(&client, auth).await;
        let source = start(&client, auth, "fork").await;
        let lease = claim(&client, auth, "v1").await.expect("the run is due");
        for position in 1..=3 {
            step(&client, auth, lease, position).await;
        }
        finish(&client, auth, lease, "fork").await;
        let ended = get_run(&client, auth, source).await;
        let ended_journal = journal(&client, auth, source).await;
        host.stop().check_secrets([&data.seed]);

        // Through the CLI, which follows foundation's request as it gains fields.
        let mut host = data.serve(Some((point, 1)));
        host.ready().await;
        let mut cli = Process::command();
        cli.args(["runs", "fork", "--run-id", &source.to_string()]);
        cli.args([
            "--from-step",
            "3",
            "--idempotency-key",
            FORK_KEY,
            "--url",
            &host.url(),
        ]);
        cli.arg("--key-file").arg(data.seed_file());
        let cli = Process::start(cli, None);
        host.at(point);
        let acknowledged = matches!(point, FaultPoint::AfterAck | FaultPoint::MidFold);
        // The CLI's answer once it came, or the CLI still waiting.
        let answered = if acknowledged {
            let answer = cli.success();
            host.kill().check_secrets([&data.seed]);
            Ok(answer)
        } else {
            host.kill().check_secrets([&data.seed]);
            Err(cli)
        };

        let mut host = data.serve(None);
        let client = host.ready().await;
        let listed = runs(&client, auth, None).await;
        // As it was, but for the one `forked` entry a fork appends to its journal (foundation#384).
        let forked = u32::from(point != FaultPoint::BeforeAppend);
        let journal_length = ended.journal_length + forked;
        let recovered = get_run(&client, auth, source).await;
        assert_eq!(
            recovered,
            Run {
                journal_length,
                ..ended.clone()
            },
            "{}: the source is as it was, but for a made fork's entry in its journal (OPR-6)",
            point.name()
        );
        let source_journal = journal(&client, auth, source).await;
        replays(&source_journal, &recovered);
        if point == FaultPoint::BeforeAppend {
            let Err(cli) = answered else { unreachable!() };
            let (status, output) = cli.finish();
            output.check_secrets([&data.seed]);
            cli_lost(status, &output);
            assert_eq!(listed.len(), 1, "no fork exists");
            assert_eq!(source_journal, ended_journal);
            assert!(claim(&client, auth, "v1").await.is_none());
            let retried = keyed_fork(&client, auth, source).await;
            assert!(
                !retried.duplicate,
                "the retry makes the fork the lost one did not"
            );
            let again = keyed_fork(&client, auth, source).await;
            assert_eq!((again.run_id, again.duplicate), (retried.run_id, true));
            assert_eq!(runs(&client, auth, None).await.len(), 2, "one fork exists");
            host.stop().check_secrets([&data.seed]);
            continue;
        }
        let [newest, _] = listed.as_slice() else {
            panic!("{}: one fork exists, {listed:?}", point.name());
        };
        let fork = newest.run_id;
        match answered {
            Ok(output) => {
                output.check_secrets([&data.seed]);
                let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert!(answer["run_id"] == fork.to_string(), "{answer}");
            }
            Err(cli) => {
                let (status, output) = cli.finish();
                output.check_secrets([&data.seed]);
                cli_lost(status, &output);
            }
        }
        let retried = keyed_fork(&client, auth, source).await;
        assert_eq!(
            (retried.run_id, retried.duplicate),
            (fork, true),
            "{}: the keyed retry answers the fork the first one made",
            point.name()
        );
        assert_eq!(
            runs(&client, auth, None).await,
            listed,
            "the retry made no run"
        );
        assert_eq!(
            journal(&client, auth, source).await,
            source_journal,
            "the retry appended nothing"
        );
        let [kept @ .., last] = source_journal.as_slice() else {
            panic!("an empty journal");
        };
        assert_eq!(kept, ended_journal, "{}", point.name());
        assert_eq!(last.kind, JournalKind::ForkTo { run: fork, step: 3 });

        let queued = get_run(&client, auth, fork).await;
        assert_eq!(
            (queued.status, queued.forked_from, queued.input.as_ref()),
            (
                RunStatus::Queued,
                Some(ForkSource {
                    run_id: source,
                    step: 3
                }),
                ended.input.as_ref()
            ),
            "{}: the fork is queued, whole",
            point.name()
        );
        let fork_journal = journal(&client, auth, fork).await;
        let carried: Vec<_> = fork_journal[1..]
            .iter()
            .map(|entry| match &entry.kind {
                JournalKind::Carried {
                    position, origin, ..
                } => (*position, *origin),
                kind => panic!("{kind:?}"),
            })
            .collect();
        assert!(matches!(fork_journal[0].kind, JournalKind::ForkFrom { .. }));
        assert_eq!(carried, [(1, source), (2, source)], "{}", point.name());
        replays(&fork_journal, &queued);

        let lease = claim(&client, auth, "v1").await.expect("the fork is due");
        assert_eq!(lease.run, fork);
        for position in 1..=2 {
            let replayed = expect_answer(begin(&client, auth, lease, position).await, "replay");
            assert_eq!(
                replayed,
                BeginStepResponse::Completed {
                    output: step_output(position)
                },
                "{}: a carried step answers its origin's outcome",
                point.name()
            );
        }
        step(&client, auth, lease, 3).await;
        finish(&client, auth, lease, "fork").await;
        let done_journal = journal(&client, auth, fork).await;
        assert!(done_journal.starts_with(&fork_journal));
        finished(&done_journal, &get_run(&client, auth, fork).await, "fork");
        host.stop().check_secrets([&data.seed]);
    }
}
