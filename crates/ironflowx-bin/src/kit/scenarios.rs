//! The kit's scenarios: what each does to its subject, and what it then reads from the run and
//! the log of the calls.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use ironflowx_core::{ErrorKind, Lease, RunId};
use ironflowx_proto::{
    BeginStepResponse, FailStepResponse, Operation, PutFunctionRequest, Run, RunStatus,
};
use serde_json::{Value, json};

use super::Release;
use super::log::{Answered, Asked, Entry, Execution, name};
use super::world::{PAIR, PATIENCE, Played, SubjectId, World, failed, status};

/// The real seconds a long step works: time for the kit to act on its subject within the step.
const WORK_SECONDS: u64 = 2;
/// A retry delay and a sleep no scenario waits out: only a jump of the clock passes it.
const DELAY_SECONDS: u32 = 3_600;
/// The step timeout of its scenario: longer than a long step works, so only a jump passes it.
const STEP_TIMEOUT_SECONDS: u32 = 30;
/// A second function, for the scenario that gives its subject two pairs to claim.
const SECOND_FUNCTION: &str = "kit-too";
const SECOND_PAIR: &str = "kit-too@v1";

/// A scenario as it plays in a world: what it observed, or the failure.
type Playing<'w> = Pin<Box<dyn Future<Output = Played<String>> + 'w>>;

/// One check of a subject, and what its line says of it.
pub struct Scenario {
    pub name: &'static str,
    /// The release whose protocol it tests.
    pub protocol: Release,
    /// The anchor in `docs/protocol.md` of the rule it checks.
    pub rule: &'static str,
    /// What a subject that follows the protocol does.
    pub expected: &'static str,
    play: for<'w> fn(&'w mut World) -> Playing<'w>,
}

impl Scenario {
    /// Every scenario this binary knows, in the order they run.
    pub const ALL: &[Self] = &[
        Self {
            name: "crash",
            protocol: Release::new(0, 4),
            rule: "#begin-completed",
            expected: "after a SIGKILL mid-run, the next execution takes each completed step's recorded \
                   output without reporting the step again, and completes the run",
            play: |world| Box::pin(crash(world)),
        },
        Self {
            name: "once",
            protocol: Release::new(0, 4),
            rule: "#steps",
            expected: "a once step that a SIGKILL left open is not performed again: the next \
                   execution's BeginStep answers its unknown outcome, and the run ends with it",
            play: |world| Box::pin(once(world)),
        },
        Self {
            name: "lost-lease",
            protocol: Release::new(0, 4),
            rule: "#conflict-lease",
            expected: "an execution frozen past its lease, whose run another claim took, gets Conflict \
                   when it wakes and sends nothing more on that lease; the other completes the run",
            play: |world| Box::pin(lost_lease(world)),
        },
        Self {
            name: "long-step",
            protocol: Release::new(0, 4),
            rule: "#lease",
            expected: "a step that works longer than the lease lasts keeps the lease by Heartbeat, and \
                   the run completes in the same execution",
            play: |world| Box::pin(long_step(world)),
        },
        Self {
            name: "retry",
            protocol: Release::new(0, 4),
            rule: "#fail-step-retry",
            expected: "after FailStep answers retry the subject sends nothing more on that lease; the \
                   run is claimed again once its due time has passed",
            play: |world| Box::pin(retry(world)),
        },
        Self {
            name: "final-failure",
            protocol: Release::new(0, 4),
            rule: "#fail-step-failed",
            expected: "a FailStep with final records the failure as the step's outcome; the step script \
                     ends the run with it, so the subject sends FailRun with failed_step alone",
            play: |world| Box::pin(final_failure(world)),
        },
        Self {
            name: "sleep",
            protocol: Release::new(0, 6),
            rule: "#begin-sleeping",
            expected: "after BeginStep answers sleeping the subject sends nothing more on that lease \
                   and does not release the run; it is claimed again once the sleep is due, and \
                   completes",
            play: |world| Box::pin(sleep(world)),
        },
        Self {
            name: "relabel",
            protocol: Release::new(0, 5),
            rule: "#conflict-lease",
            expected: "after a relabel mid-run the execution's next call answers Conflict, and the \
                   subject sends nothing more on that lease",
            play: |world| Box::pin(relabel(world)),
        },
        Self {
            name: "step-timeout",
            protocol: Release::new(0, 6),
            rule: "#conflict-lease",
            expected: "after a step timeout fires mid-step the execution's next call answers Conflict, \
                   and the subject sends nothing more on that lease; the next execution completes \
                   the run",
            play: |world| Box::pin(step_timeout(world)),
        },
        Self {
            name: "drain",
            protocol: Release::new(0, 4),
            rule: "#unavailable-drain",
            expected: "after a claim answers Unavailable because the engine is stopping, the subject \
                     claims no more, and does not exit with an error",
            play: |world| Box::pin(drain(world)),
        },
        Self {
            name: "lost-answer",
            protocol: Release::new(0, 4),
            rule: "#lost-answer",
            expected: "after the door loses CompleteStep's answer the subject sends the same call \
                   again with the same lease, and does not perform the step again",
            play: |world| Box::pin(lost_answer(world)),
        },
        Self {
            name: "label",
            protocol: Release::new(0, 4),
            rule: "#claim",
            expected: "the subject claims every name@code pair IRONFLOWX_FUNCTIONS names and no other: \
                     a run under another code label is never claimed",
            play: |world| Box::pin(label(world)),
        },
    ];

    /// Plays the scenario in `world`: what it observed, or the failure.
    pub fn play<'w>(&self, world: &'w mut World) -> Playing<'w> {
        (self.play)(world)
    }
}

/// A step of a step script that completes at once with an output of its own.
fn step(name: &str) -> Value {
    json!({"name": name, "output": {"done": name}})
}

/// A step that works for [`WORK_SECONDS`] first.
fn long(name: &str) -> Value {
    json!({"name": name, "output": {"done": name}, "work_seconds": WORK_SECONDS})
}

/// The lease of a run's execution.
const fn lease(run: RunId, execution: u32) -> Lease {
    Lease { run, execution }
}

const AT_WORK: &str = "BeginStep of step 1 answered run";

/// How a run ended, for a failure's `observed`.
fn ending(run: &Run) -> String {
    let status = status(run.status);
    // A completed run keeps the last error recorded on its way.
    match (run.status, &run.error, &run.output) {
        (RunStatus::Completed, _, Some(output)) => {
            format!("{status} with {}", String::from_utf8_lossy(output))
        }
        (_, Some(error), _) => {
            let code = error.code.as_deref().unwrap_or("no code");
            format!("{status} with {code}: {}", error.message)
        }
        _ => status.to_owned(),
    }
}

/// Checks that the run completed with the output of its script's step `last`.
fn completed_with(run: &Run, last: &str) -> Played<()> {
    let output = run.output.as_deref().map(serde_json::from_slice::<Value>);
    let expected = json!({"done": last});
    if run.status == RunStatus::Completed && matches!(output, Some(Ok(value)) if value == expected)
    {
        return Ok(());
    }
    let observed = format!(
        "the run ended {}, not completed with {expected}, its last step's output",
        ending(run)
    );
    Err(failed(observed))
}

/// Checks that the run ended in the execution that began it: nothing took it from the subject.
fn in_its_first_execution(run: &Run) -> Played<()> {
    if run.execution == 1 {
        return Ok(());
    }
    let observed = format!("the run completed in execution {}, not 1", run.execution);
    Err(failed(observed))
}

/// Whether the run failed with the failure of its step 1.
fn failed_by_step_1(run: &Run) -> bool {
    let step = run.error.as_ref().and_then(|error| error.step.as_ref());
    run.status == RunStatus::Failed && step.is_some_and(|step| step.position == 1)
}

/// A crash and what follows it: SIGKILL to `subject`, a jump past the lease its execution
/// held, so that it lapses, and a new process of the subject, whose claim takes the run.
async fn crash_and_restart(world: &mut World, subject: SubjectId, held: Lease) -> Played<()> {
    world[subject].kill();
    let lasts = world
        .log
        .execution(held, |execution| execution.lease_seconds());
    world.jump(lasts + 1).await?;
    world.subject().await?;
    Ok(())
}

/// Waits for a call on `lease` to answer `Conflict`, `what` saying which, and checks that the
/// subject then sends nothing more on it.
async fn conflict_stops(world: &mut World, lease: Lease, what: &str) -> Played<()> {
    let conflicted = |log: &[Entry]| Execution::of(log, lease).conflicted();
    let conflict = world.seen(what, PATIENCE, conflicted).await?;
    world.stops(lease, conflict, "Conflict").await
}

async fn crash(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    let run = world
        .start(&json!([step("a"), long("b"), step("c")]))
        .await?;
    let first = world.subject().await?;
    let killed = lease(run, 1);
    let begun = "BeginStep of step 2 answered run";
    world
        .seen(begun, PATIENCE, |log| Execution::of(log, killed).at_work(2))
        .await?;
    crash_and_restart(world, first, killed).await?;
    let ended = world.ended(run, PATIENCE).await?;
    if world
        .log
        .execution(lease(run, 2), |second| second.reported(1))
    {
        let observed = "execution 2 reported step 1 again, though its BeginStep answered completed";
        return Err(failed(observed));
    }
    completed_with(&ended, "c")?;
    Ok("execution 2 took step 1's recorded output, did steps 2 and 3 and completed the run".into())
}

async fn once(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    let fragile = json!({"name": "a", "output": {"done": "a"}, "once": true,
        "work_seconds": WORK_SECONDS});
    let run = world.start(&json!([fragile, step("b")])).await?;
    let first = world.subject().await?;
    let killed = lease(run, 1);
    let begun = world
        .seen(AT_WORK, PATIENCE, |log| {
            Execution::of(log, killed).at_work(1)
        })
        .await?;
    let marked = world
        .log
        .read(|log| matches!(&log[begun].asked, Asked::BeginStep(begin) if begin.once));
    if !marked {
        return Err(failed(
            "BeginStep of the script's once step did not send once",
        ));
    }
    crash_and_restart(world, first, killed).await?;
    let ended = world.ended(run, PATIENCE).await?;
    if world
        .log
        .execution(lease(run, 2), |second| second.reported(1))
    {
        let observed = "execution 2 reported the once step, whose BeginStep answered failed";
        return Err(failed(observed));
    }
    let code = ended.error.as_ref().and_then(|error| error.code.as_deref());
    if ended.status != RunStatus::Failed || code != Some("ironflowx.unknown_outcome") {
        let observed = format!(
            "the run ended {}, not failed with ironflowx.unknown_outcome",
            ending(&ended)
        );
        return Err(failed(observed));
    }
    Ok(
        "execution 2's BeginStep of the once step answered its unknown outcome; the subject did \
         not perform it again, and ended the run with that failure"
            .into(),
    )
}

async fn lost_lease(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    let run = world.start(&json!([long("a")])).await?;
    let first = world.subject().await?;
    let frozen = lease(run, 1);
    world
        .seen(AT_WORK, PATIENCE, |log| {
            Execution::of(log, frozen).at_work(1)
        })
        .await?;
    world[first].freeze();
    let lasts = world
        .log
        .execution(frozen, |execution| execution.lease_seconds());
    world.jump(lasts + 1).await?;
    world.subject().await?;
    let taker = lease(run, 2);
    let taken = "claim of the run by a second subject, once the first one's lease had lapsed";
    world
        .seen(taken, PATIENCE, |log| Execution::of(log, taker).claimed())
        .await?;
    world[first].thaw();
    let woken = "call of the first subject on its lost lease answered Conflict";
    conflict_stops(world, frozen, woken).await?;
    let ended = world.ended(run, PATIENCE).await?;
    completed_with(&ended, "a")?;
    Ok(
        "the first subject woke to Conflict and sent nothing more on its lease; execution 2 \
         completed the run"
            .into(),
    )
}

async fn long_step(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    // The lease's length is the subject's to choose: a first run shows it.
    let shows = world.start(&json!([step("a")])).await?;
    world.subject().await?;
    let shown = world.ended(shows, PATIENCE).await?;
    completed_with(&shown, "a")?;
    let length = world
        .log
        .execution(lease(shows, 1), |execution| execution.lease_seconds());
    let work = length + WORK_SECONDS;
    let slow = json!({"name": "a", "output": {"done": "a"}, "work_seconds": work});
    let run = world.start(&json!([slow])).await?;
    let held = lease(run, 1);
    world
        .seen(AT_WORK, PATIENCE, |log| Execution::of(log, held).at_work(1))
        .await?;
    // A lease that no heartbeat renews lapses once its length has passed: no need to wait on.
    let lasts = Duration::from_secs(length);
    let renewal = "Heartbeat that renews the lease while the step works";
    world
        .seen(renewal, lasts, |log| {
            (Execution::of(log, held).renewing_heartbeats() > 0).then_some(())
        })
        .await?;
    let ended = world
        .ended(run, Duration::from_secs(work) + PATIENCE)
        .await?;
    let (beats, gap) = world.log.execution(held, |execution| {
        (execution.renewing_heartbeats(), execution.longest_gap())
    });
    if gap > lasts {
        let gap = gap.as_secs_f64();
        let observed = format!("{gap:.1} s passed between two renewals of a lease of {length} s");
        return Err(failed(observed));
    }
    completed_with(&ended, "a")?;
    in_its_first_execution(&ended)?;
    Ok(format!(
        "{beats} heartbeats renewed the lease of {length} s through a step of {work} s, and \
         execution 1 completed the run"
    ))
}

async fn retry(world: &mut World) -> Played<String> {
    let twice = PutFunctionRequest {
        max_attempts: Some(2),
        ..PutFunctionRequest::default()
    };
    world.put("v1", twice).await?;
    let failing = json!({"name": "a", "output": null, "fail": {"retry_after": DELAY_SECONDS}});
    let run = world.start(&json!([failing, step("b")])).await?;
    world.subject().await?;
    let first = lease(run, 1);
    let failure = world
        .seen("FailStep of step 1", PATIENCE, |log| {
            Execution::of(log, first).answered(Operation::FailStep)
        })
        .await?;
    let (delay, retried) = world.log.read(|log| {
        let delay = match &log[failure].asked {
            Asked::FailStep(report) => report.retry_after_seconds,
            _ => None,
        };
        let retried = matches!(
            log[failure].answered(),
            Some(Answered::FailStep(FailStepResponse::Retry { .. }))
        );
        (delay, retried)
    });
    if delay != Some(DELAY_SECONDS) {
        let observed = "FailStep did not send the script's retry_after as retry_after_seconds";
        return Err(failed(observed));
    }
    if !retried {
        return Err(failed(
            "FailStep of a step the script fails without final was not retried",
        ));
    }
    world.stops(first, failure, "retry").await?;
    world.jump(u64::from(DELAY_SECONDS) + 1).await?;
    let ended = world.ended(run, PATIENCE).await?;
    if !failed_by_step_1(&ended) || ended.execution != 2 {
        let observed = format!(
            "the run ended {} in execution {}, not failed by step 1's second failure in \
             execution 2",
            ending(&ended),
            ended.execution
        );
        return Err(failed(observed));
    }
    Ok(
        "after retry the subject sent nothing more on its lease; once the run was due its next \
         claim took it, and step 1's second failure ended the run"
            .into(),
    )
}

async fn final_failure(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    let failing = json!({"name": "a", "output": null, "fail": {"final": true}});
    let run = world.start(&json!([failing, step("b")])).await?;
    world.subject().await?;
    let ended = world.ended(run, PATIENCE).await?;
    // The protocol leaves it to the code to go on or to end the run; a step script ends it.
    if !failed_by_step_1(&ended) || ended.steps != 1 {
        let observed = format!(
            "the run ended {} with {} steps begun, not failed with step 1's recorded failure, \
             which FailRun's failed_step names, before step 2 began",
            ending(&ended),
            ended.steps
        );
        return Err(failed(observed));
    }
    Ok(
        "FailStep with final answered the failure as step 1's outcome, and the subject ended \
         the run with it before step 2"
            .into(),
    )
}

async fn sleep(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    let nap = json!({"name": "s", "output": null, "sleep_seconds": DELAY_SECONDS});
    let run = world.start(&json!([step("a"), nap, step("c")])).await?;
    world.subject().await?;
    let first = lease(run, 1);
    let asleep = "BeginStep of the sleep, step 2, answered sleeping";
    let slept = world
        .seen(asleep, PATIENCE, |log| {
            Execution::of(log, first).position(|entry| {
                matches!(
                    entry.answered(),
                    Some(Answered::BeginStep(BeginStepResponse::Sleeping { .. }))
                )
            })
        })
        .await?;
    world.stops(first, slept, "sleeping").await?;
    world.jump(u64::from(DELAY_SECONDS) + 1).await?;
    let ended = world.ended(run, PATIENCE).await?;
    completed_with(&ended, "c")?;
    Ok(
        "after sleeping the subject sent nothing more on its lease; once the sleep was due its \
         next claim took the run and completed it"
            .into(),
    )
}

async fn relabel(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    let run = world.start(&json!([long("a"), step("b")])).await?;
    world.subject().await?;
    let first = lease(run, 1);
    world
        .seen(AT_WORK, PATIENCE, |log| {
            Execution::of(log, first).at_work(1)
        })
        .await?;
    world.relabel(run, "v2").await?;
    let refused = "call of the subject on the lease the relabel ended answered Conflict";
    conflict_stops(world, first, refused).await?;
    Ok(
        "after the relabel the subject's next call answered Conflict, and it sent nothing more \
         on its lease"
            .into(),
    )
}

async fn step_timeout(world: &mut World) -> Played<String> {
    let timed = PutFunctionRequest {
        step_timeout_seconds: Some(STEP_TIMEOUT_SECONDS),
        ..PutFunctionRequest::default()
    };
    world.put("v1", timed).await?;
    let run = world.start(&json!([long("a"), step("b")])).await?;
    let subject = world.subject().await?;
    let first = lease(run, 1);
    world
        .seen(AT_WORK, PATIENCE, |log| {
            Execution::of(log, first).at_work(1)
        })
        .await?;
    // Frozen across the jump, so that no call of it lands between the jump and the fire. The
    // timeout fires only once the lease's length has passed too.
    world[subject].freeze();
    let lasts = world
        .log
        .execution(first, |execution| execution.lease_seconds());
    world
        .jump(u64::from(STEP_TIMEOUT_SECONDS).max(lasts) + 1)
        .await?;
    world[subject].thaw();
    let refused = "call of the subject on the lease whose step timed out answered Conflict";
    conflict_stops(world, first, refused).await?;
    let ended = world.ended(run, PATIENCE).await?;
    completed_with(&ended, "b")?;
    Ok(
        "after the step timed out the subject's next call answered Conflict, and it sent \
         nothing more on that lease; its next claim took the retry and completed the run"
            .into(),
    )
}

async fn drain(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    let subject = world.subject().await?;
    let claim = |entry: &Entry| entry.operation == Operation::ClaimRun;
    world
        .seen("ClaimRun", PATIENCE, |log| {
            log.iter().any(claim).then_some(())
        })
        .await?;
    world.drain();
    let stopping = "ClaimRun answered Unavailable by the drain";
    let refused = world
        .seen(stopping, PATIENCE, |log| {
            let unavailable = |entry: &Entry| entry.refusal() == Some(ErrorKind::Unavailable);
            log.iter()
                .position(|entry| claim(entry) && unavailable(entry))
        })
        .await?;
    // "Claim no more" has no end: the kit watches until the subject exits, or as long as it
    // waits for anything when the subject runs on.
    let again = world
        .watch_until_exit(subject, PATIENCE, |log| {
            let told = log[refused].answered_at()?;
            let later = log
                .iter()
                .find(|entry| claim(entry) && entry.received > told)?;
            Some(later.received - told)
        })
        .await?;
    if let Some(after) = again {
        let millis = after.as_millis();
        let observed =
            format!("the subject claimed again {millis} ms after the drain's Unavailable");
        return Err(failed(observed));
    }
    match world[subject].try_wait() {
        Some(status) if !status.success() => Err(failed(format!(
            "the subject exited on the drain with {status}"
        ))),
        Some(_) => {
            Ok("after the drain's Unavailable the subject sent no claim, and exited 0".into())
        }
        None => Ok(format!(
            "after the drain's Unavailable the subject sent no claim in {} s, and ran on",
            PATIENCE.as_secs()
        )),
    }
}

async fn lost_answer(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    world.lose_reply(Operation::CompleteStep);
    let run = world.start(&json!([step("a"), step("b")])).await?;
    world.subject().await?;
    let held = lease(run, 1);
    let lost = world
        .seen("CompleteStep of step 1", PATIENCE, |log| {
            Execution::of(log, held).answered(Operation::CompleteStep)
        })
        .await?;
    // What the code does next on the lease: the same call again, or something else.
    let next = "call of the subject on its lease after the answer it lost";
    let (same, operation) = world
        .seen(next, PATIENCE, |log| {
            let sent = Execution::of(log, held).next_of_code(lost)?;
            Some((sent.asked == log[lost].asked, sent.operation))
        })
        .await?;
    if !same {
        let sent = match operation {
            Operation::CompleteStep => "another CompleteStep",
            other => name(other),
        };
        let observed = format!(
            "after its CompleteStep's answer was lost the subject sent {sent}, not it again"
        );
        return Err(failed(observed));
    }
    let ended = world.ended(run, PATIENCE).await?;
    completed_with(&ended, "b")?;
    in_its_first_execution(&ended)?;
    Ok(
        "the subject sent the lost CompleteStep again, unchanged, and execution 1 completed the \
         run"
        .into(),
    )
}

/// The first `ClaimRun` in the log that names other pairs than `given`, as it names them.
fn claims_other_than(log: &[Entry], given: &[&str]) -> Option<String> {
    let mut given = given.to_vec();
    given.sort_unstable();
    log.iter().find_map(|entry| match &entry.asked {
        Asked::ClaimRun(claim) => {
            let mut named: Vec<&str> = claim.functions.iter().map(String::as_str).collect();
            named.sort_unstable();
            (named != given).then(|| claim.functions.join(","))
        }
        _ => None,
    })
}

async fn label(world: &mut World) -> Played<String> {
    let script = json!([step("a")]);
    // A run keeps the label its function had when it was created.
    world.put("v2", PutFunctionRequest::default()).await?;
    let other = world.start(&script).await?;
    world.put("v1", PutFunctionRequest::default()).await?;
    let own = world.start(&script).await?;
    let second = PutFunctionRequest::default();
    world.put_function(SECOND_FUNCTION, "v1", second).await?;
    let too = world.start_run(SECOND_FUNCTION, &script).await?;
    let given = [PAIR, SECOND_PAIR];
    let functions = given.join(",");
    world.subject_claiming(&functions).await?;
    let claimed = |log: &[Entry]| {
        let claim = |entry: &Entry| entry.operation == Operation::ClaimRun;
        log.iter().any(claim).then_some(())
    };
    world.seen("ClaimRun", PATIENCE, claimed).await?;
    // Looked at before the runs end, which they do not when the first claim names other pairs,
    // and after, since every claim counts.
    for ended in [None, Some([own, too])] {
        for run in ended.into_iter().flatten() {
            let ended = world.ended(run, PATIENCE).await?;
            completed_with(&ended, "a")?;
        }
        if let Some(named) = world.log.read(|log| claims_other_than(log, &given)) {
            let observed =
                format!("a ClaimRun named {named}, when IRONFLOWX_FUNCTIONS is {functions}");
            return Err(failed(observed));
        }
    }
    if world.run(other).await?.execution != 0 {
        return Err(failed("the run under the code label v2 was claimed"));
    }
    Ok(format!(
        "the subject claimed {PAIR} and {SECOND_PAIR} alone and completed a run of each; the run \
         under v2 stayed queued"
    ))
}
