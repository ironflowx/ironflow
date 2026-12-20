//! 0.6's timers, with the host or the executor killed: a fire's batch, sleeping runs, run timeouts
//! that passed while the host was down, and a step that hangs past its timeout (#84).
// As in `runs.rs`: a field a later foundation adds takes its default.
#![allow(clippy::needless_update)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ironflowx_core::{FaultPoint, Lease, RunId, Scope, Secret, Timestamp};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, ClaimRunRequest, Client, CompleteStepRequest,
    CreateKeyRequest, JournalEntry, JournalKind, ListEventsRequest, Operations as _,
    PutFunctionRequest, Run, RunStatus, StartRunRequest,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::{JoinSet, block_in_place};

use super::claim::claim_after_fold;
use super::runs::{Data, Executors, FUNCTION, POINTS, WAIT, get_run, journal, replays};
use super::{Process, call, expect_answer};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/server_crash/timers.py");
/// The shortest lease, which a step's timeout waits for after an open.
const LEASE_SECONDS: u32 = 10;
/// The most runs one record fires.
const BATCH: usize = 500;

/// The machine's clock, which is the host's.
fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    i64::try_from(since.unwrap().as_millis()).unwrap()
}

async fn until(millis: i64) {
    let left = u64::try_from(millis - now()).unwrap_or(0);
    tokio::time::sleep(Duration::from_millis(left)).await;
}

/// A host's client and the seed's call, for calls made at once.
#[derive(Clone)]
struct Door(Arc<(Client, Call)>);

impl Door {
    async fn of(host: &mut Process, seed: &Secret) -> Self {
        // Waits for the host's address on this thread, which other cases need meanwhile.
        block_in_place(|| host.url());
        Self(Arc::new((host.ready().await, call(seed))))
    }

    fn client(&self) -> &Client {
        &self.0.0
    }

    fn auth(&self) -> &Call {
        &self.0.1
    }

    /// What `f` gives for each item, in order, sixteen at once.
    async fn each<T, R, F>(&self, items: impl IntoIterator<Item = T>, f: fn(Self, T) -> F) -> Vec<R>
    where
        F: Future<Output = R> + Send + 'static,
        T: Send + 'static,
        R: Send + 'static,
    {
        let room = Arc::new(Semaphore::new(16));
        let mut tasks = JoinSet::new();
        for (n, item) in items.into_iter().enumerate() {
            let (door, room) = (self.clone(), room.clone());
            tasks.spawn(async move {
                let _held = room.acquire().await.unwrap();
                (n, f(door, item).await)
            });
        }
        let done: BTreeMap<_, _> = tasks.join_all().await.into_iter().collect();
        done.into_values().collect()
    }

    async fn put(&self, function: PutFunctionRequest) {
        let request = PutFunctionRequest {
            code: "v1".into(),
            ..function
        };
        expect_answer(
            self.client().put_function(self.auth(), request).await,
            "put",
        );
    }

    async fn start(self, (function, input): (String, Value)) -> RunId {
        let request = StartRunRequest {
            function,
            input: Some(input.to_string().into_bytes()),
            ..Default::default()
        };
        let started = self.client().start_run(self.auth(), request).await;
        expect_answer(started, "start").run_id
    }

    /// Claims a run of `function` that is due, under the lease `seconds`, after a read that waits
    /// for every acknowledged fold, as `runs`' `claim` does (#100).
    async fn claim(self, (function, seconds): (String, u32)) -> Lease {
        let request = ClaimRunRequest {
            functions: vec![format!("{function}@v1")],
            lease_seconds: Some(seconds),
            wait_seconds: Some(0),
            ..Default::default()
        };
        let (client, auth) = (self.client(), self.auth());
        let claim = claim_after_fold(client, auth, None, auth, request).await;
        expect_answer(claim, "claim").expect("a run is due").lease
    }

    async fn begin(&self, request: BeginStepRequest) -> BeginStepResponse {
        expect_answer(
            self.client().begin_step(self.auth(), request).await,
            "begin",
        )
    }

    /// Begins the first step, "reserve".
    async fn reserve(self, lease: Lease) {
        let begun = self.begin(first(lease)).await;
        assert!(matches!(begun, BeginStepResponse::Run { .. }), "{begun:?}");
    }

    /// The run and its journal as they are at one moment, the journal replaying to the run (OPR-1).
    async fn look(self, run: RunId) -> Seen {
        let started = Instant::now();
        loop {
            let journal = journal(self.client(), self.auth(), run).await;
            let run = get_run(self.client(), self.auth(), run).await;
            // Otherwise a fire or an executor came between the two reads.
            if run.journal_length as usize == journal.len() {
                replays(&journal, &run);
                return Seen { run, journal };
            }
            let read = journal.len();
            assert!(started.elapsed() < WAIT, "{read} entries read of {run:?}");
        }
    }

    async fn look_at(&self, runs: &[RunId]) -> Vec<Seen> {
        self.each(runs.to_vec(), Self::look).await
    }

    /// Looks at the runs until `done` holds of each.
    async fn look_until(
        &self,
        runs: &[RunId],
        what: &str,
        wait: Duration,
        done: impl Fn(&Seen) -> bool,
    ) -> Vec<Seen> {
        let started = Instant::now();
        loop {
            let seen = self.look_at(runs).await;
            let left = seen.iter().filter(|seen| !done(seen)).count();
            if left == 0 {
                return seen;
            }
            assert!(started.elapsed() < wait, "{left} runs not {what} in time");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The runs `ironflowx.run.failed` names, each with the event's time.
    async fn failure_events(&self) -> Vec<(String, Timestamp)> {
        let (mut events, mut cursor) = (Vec::new(), None);
        loop {
            let request = ListEventsRequest {
                name: Some("ironflowx.run.failed".into()),
                cursor,
                ..Default::default()
            };
            let page = self.client().list_events(self.auth(), request).await;
            let page = expect_answer(page, "events");
            for event in page.events {
                let data: Value = serde_json::from_slice(&event.data).unwrap();
                events.push((data["run_id"].as_str().unwrap().to_owned(), event.time));
            }
            cursor = page.next;
            if cursor.is_none() {
                return events;
            }
        }
    }

    async fn execute_key(&self) -> Secret {
        let request = CreateKeyRequest {
            scopes: [Scope::Execute].into(),
            ..Default::default()
        };
        let created = self.client().create_key(self.auth(), request).await;
        expect_answer(created, "an executor's key").key
    }
}

fn first(lease: Lease) -> BeginStepRequest {
    BeginStepRequest {
        lease: lease.to_string(),
        position: 1,
        name: "reserve".into(),
        ..Default::default()
    }
}

#[derive(Debug, Clone)]
struct Seen {
    run: Run,
    journal: Vec<JournalEntry>,
}

/// That no entry of `before` changed or went in `after` (OPR-2).
fn kept(before: &[Seen], after: &[Seen]) {
    assert_eq!(before.len(), after.len());
    for (before, after) in before.iter().zip(after) {
        assert!(
            after.journal.starts_with(&before.journal),
            "{}: {:?}\nthen {:?}",
            before.run.run_id,
            before.journal,
            after.journal
        );
    }
}

/// What a fire takes: runs past their own timeout, or runs whose step is past its.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    Runs,
    Steps,
}

/// A host killed at each writer point of the one record its timer driver fires, with six runs due:
/// the batch is there whole, or not at all and fires whole after the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fire_whole_or_none() {
    let mut cases = JoinSet::new();
    for due in [Due::Runs, Due::Steps] {
        for point in POINTS {
            for rebuild in [false, true] {
                cases.spawn(fired_at(due, point, rebuild));
            }
        }
    }
    cases.join_all().await;
}

async fn fired_at(due: Due, point: FaultPoint, rebuild: bool) {
    let case = format!("{due:?}, {}, rebuild {rebuild}", point.name());
    let data = Data::new();
    let mut host = data.serve(None);
    let door = Door::of(&mut host, &data.seed).await;
    // A step's last attempt is the batch's two-entry half: the failure, and the run released.
    let last = format!("{FUNCTION}-last");
    for (name, attempts) in [(FUNCTION, 2), (&last, 1)] {
        let function = PutFunctionRequest {
            name: name.into(),
            max_attempts: Some(attempts),
            // Longer than a loaded machine takes to set the batch up and stop the host.
            run_timeout_seconds: (due == Due::Runs).then_some(20),
            step_timeout_seconds: (due == Due::Steps).then_some(20),
            ..Default::default()
        };
        door.put(function).await;
    }
    let functions = [FUNCTION, &last].map(|name| vec![(name.to_owned(), json!(null)); 3]);
    let runs = door.each(functions.concat(), Door::start).await;
    // Runs time out queued and held alike; a step only when held.
    let held = [FUNCTION, &last].map(|name| {
        let count = if due == Due::Runs { 1 } else { 3 };
        vec![(name.to_owned(), LEASE_SECONDS); count]
    });
    let leases = door.each(held.concat(), Door::claim).await;
    door.each(leases, Door::reserve).await;
    let before = door.look_at(&runs).await;
    host.stop().check_secrets([&data.seed]);
    for seen in &before {
        assert_eq!(seen.run.error, None, "{case}: nothing fired yet");
        for deadline in [seen.run.deadline, seen.run.step_deadline]
            .into_iter()
            .flatten()
        {
            until(deadline.as_millis() + 1).await;
        }
    }

    // Nothing but the driver appends from here, so the first record is its fire.
    let armed = now();
    let mut host = data.serve(Some((point, 1)));
    let door = Door::of(&mut host, &data.seed).await;
    let fires = WAIT + Duration::from_secs(LEASE_SECONDS.into());
    block_in_place(|| host.at_within(point, fires));
    if matches!(point, FaultPoint::BeforeAppend | FaultPoint::AfterFsync) {
        let parked = door.look_at(&runs).await;
        for (before, parked) in before.iter().zip(&parked) {
            assert_eq!(before.journal, parked.journal, "{case}: nothing shows yet");
        }
    }
    host.kill().check_secrets([&data.seed]);
    let killed = now();
    if rebuild {
        data.drop_read_store();
    }

    let mut host = data.serve(None);
    let door = Door::of(&mut host, &data.seed).await;
    let wait = WAIT + Duration::from_secs(LEASE_SECONDS.into());
    let fired = |seen: &Seen| seen.run.error.is_some();
    let after = door.look_until(&runs, "fired", wait, fired).await;
    kept(&before, &after);

    let mut times = BTreeSet::new();
    for (n, (before, after)) in before.iter().zip(&after).enumerate() {
        let new = &after.journal[before.journal.len()..];
        times.extend(new.iter().map(|entry| entry.at));
        let kinds: Vec<_> = new.iter().map(|entry| &entry.kind).collect();
        let code = match due {
            Due::Runs => {
                assert!(
                    matches!(kinds[..], [JournalKind::Failed { .. }]),
                    "{case}: {kinds:?}"
                );
                "ironflowx.run_timed_out"
            }
            Due::Steps => {
                match kinds[..] {
                    [
                        JournalKind::StepFailed {
                            due_at: Some(_), ..
                        },
                    ] => assert!(n < 3, "{case}"),
                    [
                        JournalKind::StepFailed { due_at: None, .. },
                        JournalKind::Released { .. },
                    ] => assert!(n >= 3, "{case}"),
                    _ => panic!("{case}: half timed out: {kinds:?}"),
                }
                "ironflowx.step_timed_out"
            }
        };
        let error = after.run.error.as_ref().unwrap();
        assert_eq!(error.code.as_deref(), Some(code), "{case}");
    }
    // One record, so one time: the killed host's, or, if its record was not appended, this one's.
    let [at] = times.iter().collect::<Vec<_>>()[..] else {
        panic!("{case}: fired in parts, at {times:?}");
    };
    let at = at.as_millis();
    let opened = if point == FaultPoint::BeforeAppend {
        assert!(at >= killed, "{case}: fired after the restart");
        killed
    } else {
        assert!(
            (armed..=killed).contains(&at),
            "{case}: fired before the kill"
        );
        armed
    };
    let events = door.failure_events().await;
    if due == Due::Runs {
        let named: Vec<_> = events.iter().map(|(run, _)| run.clone()).collect();
        let unique: BTreeSet<_> = named.iter().cloned().collect();
        assert_eq!(named.len(), runs.len(), "{case}: one event a run");
        assert_eq!(
            unique,
            runs.iter().map(RunId::to_string).collect(),
            "{case}"
        );
        assert!(
            events.iter().all(|(_, time)| time.as_millis() == at),
            "{case}"
        );
    } else {
        assert!(events.is_empty(), "{case}: no run failed");
        let lease = i64::from(LEASE_SECONDS) * 1_000;
        assert!(
            at >= opened + lease,
            "{case}: a step timed out before a lease's length"
        );
    }
    host.stop().check_secrets([&data.seed]);
}

/// More runs than one record fires, all past their timeout while the host was down: each fires
/// within seconds of the open, and a step past its timeout only a lease's length after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overdue_timeouts_fire_after_open() {
    let mut cases = JoinSet::new();
    for rebuild in [false, true] {
        cases.spawn(overdue(rebuild));
    }
    cases.join_all().await;
}

async fn overdue(rebuild: bool) {
    const RUNS: usize = BATCH + 100;
    let data = Data::new();
    let mut host = data.serve(None);
    let door = Door::of(&mut host, &data.seed).await;
    let slow = format!("{FUNCTION}-step");
    door.put(PutFunctionRequest {
        name: FUNCTION.into(),
        run_timeout_seconds: Some(40),
        ..Default::default()
    })
    .await;
    door.put(PutFunctionRequest {
        name: slow.clone(),
        max_attempts: Some(1),
        step_timeout_seconds: Some(20),
        ..Default::default()
    })
    .await;
    let steps = door
        .each(vec![(slow.clone(), json!(null)); 3], Door::start)
        .await;
    let inputs = vec![(FUNCTION.to_owned(), json!(null)); RUNS];
    let runs = door.each(inputs, Door::start).await;
    // Last, so that the host goes before they time out.
    let leases = door.each(vec![(slow, LEASE_SECONDS); 3], Door::claim).await;
    door.each(leases, Door::reserve).await;
    let before = door.look_at(&steps).await;
    host.kill().check_secrets([&data.seed]);
    let down = now();
    // The last deadline of them all is a run's: longer than the timeout of each.
    until(down + 40_000).await;
    if rebuild {
        data.drop_read_store();
    }

    let opened = now();
    // Held before its second append, the host shows what its first record fired. Two records may
    // carry one time, which the ledger only keeps from going back.
    let mut host = data.serve(Some((FaultPoint::BeforeAppend, 2)));
    let door = Door::of(&mut host, &data.seed).await;
    block_in_place(|| host.at(FaultPoint::BeforeAppend));
    let ended = |seen: &Seen| seen.run.ended_at.is_some();
    let first = door.look_at(&runs).await;
    let fired = first.iter().filter(|seen| ended(seen)).count();
    assert_eq!(fired, BATCH, "the runs of the first record");
    host.release();
    let after = door.look_until(&runs, "timed out", WAIT, ended).await;
    kept(&first, &after);
    for seen in &after {
        assert!(
            matches!(
                &seen.journal[..],
                [_, JournalEntry { kind: JournalKind::Failed { error, .. }, .. }]
                    if error.code.as_deref() == Some("ironflowx.run_timed_out")
            ),
            "{:?}",
            seen.journal
        );
        let at = seen.run.ended_at.unwrap().as_millis();
        assert!(at >= opened, "every run was overdue at the open");
        assert!(
            at < opened + 10_000,
            "fired {} ms after the open",
            at - opened
        );
    }
    assert_eq!(door.failure_events().await.len(), RUNS, "one event a run");

    let wait = WAIT + Duration::from_secs(LEASE_SECONDS.into());
    let fired = |seen: &Seen| seen.run.error.is_some();
    let after = door.look_until(&steps, "timed out", wait, fired).await;
    kept(&before, &after);
    for seen in &after {
        let failed = seen.journal.iter().find_map(|entry| match &entry.kind {
            JournalKind::StepFailed { error, .. } => Some((entry.at, error.code.clone())),
            _ => None,
        });
        let (at, code) = failed.expect("the step failed");
        assert_eq!(code.as_deref(), Some("ironflowx.step_timed_out"));
        let after_open = at.as_millis() - opened;
        assert!(
            after_open >= i64::from(LEASE_SECONDS) * 1_000,
            "a step timed out {after_open} ms after the open"
        );
    }
    host.stop().check_secrets([&data.seed]);
}

/// 200 sleeping runs, through four kills of the host: two while every one sleeps, and two of the
/// host and two executors as they wake, at seeded moments, with the read store deleted at a seeded
/// half. Each wakes once, at its own due time, and finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sleeps_random_kill() {
    const RUNS: usize = 200;
    const KILLS: usize = 4;
    let (seed, mixed) = super::seeded();
    let pick = |shift: u32, of: u64| (mixed >> shift) % of;
    // Each way to take half the kills.
    let halves = [0b0011, 0b0101, 0b0110, 0b1001, 0b1010, 0b1100];
    let half = halves[pick(0, 6) as usize];
    let asleep = [pick(8, 1_500), pick(20, 1_500)];
    let woken = [20 + pick(32, 50), 100 + pick(40, 60)];
    use std::io::Write as _;
    writeln!(
        std::io::stderr(),
        "SERVER_CRASH_SEED={seed} ci/server-crash.sh sleeps_random_kill (killed {asleep:?} ms \
         after an open and with {woken:?} runs finished, read stores deleted {half:04b})",
    )
    .expect("print replay seed");
    let data = Data::new();
    let mut host = data.serve(None);
    let mut door = Door::of(&mut host, &data.seed).await;
    door.put(PutFunctionRequest {
        name: FUNCTION.into(),
        ..Default::default()
    })
    .await;
    let key = door.execute_key().await;
    let inputs = (0..RUNS).map(|n| {
        let input = json!({ "tag": format!("r{n}"), "sleep": 1 });
        (FUNCTION.to_owned(), input)
    });
    let runs = door.each(inputs, Door::start).await;
    let leases = door
        .each(vec![(FUNCTION.to_owned(), 900); RUNS], Door::claim)
        .await;
    door.each(leases.clone(), reserved).await;
    // Each its own due time, 25 ms apart, the first far enough off that on a loaded machine too
    // every run is asleep first, and through the first two kills.
    let wake = now() + 30_000;
    let naps = leases.into_iter().enumerate().map(|(n, lease)| {
        let due = wake + 25 * i64::try_from(n).unwrap();
        (lease, Timestamp::from_millis(due))
    });
    let due: HashMap<RunId, Timestamp> = door.each(naps, nap).await.into_iter().collect();
    assert_eq!(due.len(), RUNS, "each run sleeps");
    let mut before = door.look_at(&runs).await;
    let still_asleep = |seen: &[Seen]| {
        for Seen { run, .. } in seen {
            assert_eq!(run.status, RunStatus::Queued, "{run:?}");
            assert_eq!(
                (run.due_at, run.lease_until),
                (Some(due[&run.run_id]), None)
            );
        }
    };
    still_asleep(&before);

    for kill in 0..KILLS {
        let executors = if kill < 2 {
            tokio::time::sleep(Duration::from_millis(asleep[kill])).await;
            None
        } else {
            let executors = Executors::performing(SCRIPT, &data, &host.url(), &key, kill);
            let started = Instant::now();
            while finished(&data) < woken[kill - 2] as usize {
                assert!(started.elapsed() < Duration::from_secs(90), "the runs wake");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Some(executors)
        };
        host.kill().check_secrets([&data.seed, &key]);
        drop(executors);
        if half >> kill & 1 == 1 {
            data.drop_read_store();
        }
        host = data.serve(None);
        door = Door::of(&mut host, &data.seed).await;
        let after = door.look_at(&runs).await;
        kept(&before, &after);
        if kill < 2 {
            assert!(now() < wake, "the sleeps outlast the first two kills");
            still_asleep(&after);
        }
        before = after;
    }
    let executors = Executors::performing(SCRIPT, &data, &host.url(), &key, KILLS);
    let ended = |seen: &Seen| seen.run.ended_at.is_some();
    let wait = Duration::from_secs(120);
    let after = door.look_until(&runs, "finished", wait, ended).await;
    kept(&before, &after);

    let work = fs::read_to_string(data.work()).unwrap();
    for (n, Seen { run, journal }) in after.iter().enumerate() {
        let tag = format!("r{n}");
        assert_eq!(run.status, RunStatus::Completed, "{tag}: {run:?}");
        let output: Value = serde_json::from_slice(run.output.as_deref().unwrap()).unwrap();
        assert_eq!(output, json!({ "tag": tag, "done": true }));
        let due = due[&run.run_id];
        let (mut naps, mut claims, mut ends, mut sends) = (0, 0, 0, 0);
        for entry in journal {
            match &entry.kind {
                JournalKind::StepBegan {
                    position: 2,
                    sleep_until,
                    ..
                } => {
                    assert_eq!(*sleep_until, Some(due), "{tag}");
                    naps += 1;
                }
                JournalKind::Claimed { .. } if naps > 0 => {
                    assert!(entry.at >= due, "{tag} woke at {:?}, due {due:?}", entry.at);
                    claims += 1;
                }
                JournalKind::StepCompleted {
                    position: 2,
                    output,
                    ..
                } => {
                    assert!(claims > 0 && output == b"null", "{tag}: {journal:?}");
                    ends += 1;
                }
                JournalKind::StepBegan { position: 3, .. } => sends += 1,
                _ => {}
            }
        }
        assert_eq!(
            (naps, ends),
            (1, 1),
            "{tag}: one sleep, ended once: {journal:?}"
        );
        // Only a kill repeats the step after the sleep, and each time under another execution.
        let ran = work
            .lines()
            .filter(|line| **line == format!("{tag} notify"))
            .count();
        assert!((1..=sends).contains(&ran), "{tag}: {ran} of {sends} begins");
        assert!(
            !work.contains(&format!("{tag} reserve\n")),
            "{tag}: a recorded step ran again"
        );
    }
    drop(executors);
    host.stop().check_secrets([&data.seed, &key]);
}

/// How many runs have ended their last step.
fn finished(data: &Data) -> usize {
    let work = fs::read_to_string(data.work()).unwrap_or_default();
    let done = work.lines().filter(|line| line.ends_with(" notify done"));
    done.collect::<BTreeSet<_>>().len()
}

/// Performs the first step, with no output.
async fn reserved(door: Door, lease: Lease) {
    door.clone().reserve(lease).await;
    let request = CompleteStepRequest {
        lease: lease.to_string(),
        position: 1,
        output: None,
        ..Default::default()
    };
    let done = door.client().complete_step(door.auth(), request).await;
    expect_answer(done, "complete step");
}

/// Begins the second step, "nap", a sleep until `due`.
async fn nap(door: Door, (lease, due): (Lease, Timestamp)) -> (RunId, Timestamp) {
    let request = BeginStepRequest {
        position: 2,
        name: "nap".into(),
        sleep_until: Some(due),
        ..first(lease)
    };
    let begun = door.begin(request).await;
    assert_eq!(begun, BeginStepResponse::Sleeping { due_at: due });
    (lease.run, due)
}

/// Two executors killed at a seeded moment inside a step with a timeout of 5 seconds: the engine
/// fails each attempt. One run's second attempt ends, and the run completes; the other's hangs and
/// its executor is killed again, and the run fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_step_random_kill() {
    let (seed, mixed) = super::seeded();
    // From the hung step's begin, with time to spare before its timeout.
    let delays = [mixed % 3_000, (mixed >> 16) % 3_000];
    use std::io::Write as _;
    writeln!(
        std::io::stderr(),
        "SERVER_CRASH_SEED={seed} ci/server-crash.sh timed_step_random_kill (killed {delays:?} ms \
         into the step)",
    )
    .expect("print replay seed");
    let data = Data::new();
    let mut host = data.serve(None);
    let door = Door::of(&mut host, &data.seed).await;
    // So that a timeout fires at its deadline, well before the killed executor's lease lapses.
    tokio::time::sleep(Duration::from_secs(LEASE_SECONDS.into())).await;
    door.put(PutFunctionRequest {
        name: FUNCTION.into(),
        max_attempts: Some(2),
        ..Default::default()
    })
    .await;
    let key = door.execute_key().await;
    let inputs = [("retried", 2), ("spent", 0)].map(|(tag, succeeds)| {
        let input = json!({ "tag": tag, "succeeds": succeeds });
        (FUNCTION.to_owned(), input)
    });
    let runs = door.each(inputs, Door::start).await;
    let lines = |line: &str| {
        let work = fs::read_to_string(data.work()).unwrap_or_default();
        work.lines().filter(|l| *l == line).count()
    };
    for (round, delay) in delays.into_iter().enumerate() {
        let executors = Executors::performing(SCRIPT, &data, &host.url(), &key, round);
        let started = Instant::now();
        while lines("retried reserve") <= round || lines("spent reserve") <= round {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "attempt {round}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if round == 1 {
            // The attempt that ends has its run completed before the kill of the other.
            let ended = |seen: &Seen| seen.run.ended_at.is_some();
            door.look_until(&runs[..1], "completed", WAIT, ended).await;
        }
        // Each run that hangs now: both at first, then the one whose second attempt hangs too.
        let hung = door.look_at(&runs[round..]).await;
        let deadlines = hung.iter().map(|seen| seen.run.step_deadline);
        let deadline = deadlines.min().flatten().expect("an open step's deadline");
        until(deadline.as_millis() - 5_000 + i64::try_from(delay).unwrap()).await;
        drop(executors);
        assert!(now() < deadline.as_millis(), "killed inside the step");
    }
    let executors = Executors::performing(SCRIPT, &data, &host.url(), &key, 2);
    let ended = |seen: &Seen| seen.run.ended_at.is_some();
    let wait = Duration::from_secs(60);
    let after = door.look_until(&runs, "ended", wait, ended).await;
    let [retried, spent] = &after[..] else {
        panic!("two runs")
    };
    assert_eq!(retried.run.status, RunStatus::Completed, "{retried:?}");
    assert_eq!(timeouts(retried), [(1, true)]);
    assert_eq!(lines("retried reserve"), 2);
    assert_eq!(lines("retried reserve done"), 1, "the step ended once");
    assert_eq!(spent.run.status, RunStatus::Failed, "{spent:?}");
    let error = spent.run.error.as_ref().unwrap();
    assert_eq!(error.code.as_deref(), Some("ironflowx.step_timed_out"));
    assert_eq!(timeouts(spent), [(1, true), (2, false)]);
    assert_eq!(lines("spent reserve"), 2, "no attempt past the last");
    assert_eq!(lines("spent reserve done"), 0);
    drop(executors);
    host.stop().check_secrets([&data.seed, &key]);
}

/// Each failure of a run's steps, by a timeout at or after the deadline its begin set: its attempt,
/// and whether the step is retried.
fn timeouts(seen: &Seen) -> Vec<(u32, bool)> {
    let mut deadline = None;
    let mut failures = Vec::new();
    for entry in &seen.journal {
        match &entry.kind {
            JournalKind::StepBegan { deadline: d, .. } => deadline = *d,
            JournalKind::StepFailed {
                attempt,
                due_at,
                error,
                ..
            } => {
                assert_eq!(error.code.as_deref(), Some("ironflowx.step_timed_out"));
                let deadline = deadline.expect("the begin set a deadline");
                assert!(entry.at >= deadline, "{seen:?}");
                failures.push((*attempt, due_at.is_some()));
            }
            JournalKind::Claimed { lost_leases, .. } => assert_eq!(*lost_leases, None, "{seen:?}"),
            _ => {}
        }
    }
    failures
}
