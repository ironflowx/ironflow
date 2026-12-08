//! The kit's scenarios: what each does to its subject, and what it then reads from the run and
//! the log of the calls.

use std::time::{Duration, Instant};

use ironflowx_core::{ErrorKind, RunId};
use ironflowx_proto::{
    BeginStepResponse, FailStepResponse, Operation, PutFunctionRequest, Run, RunStatus,
};
use serde_json::{Value, json};

use super::Release;
use super::log::{Answered, Asked, Entry};
use super::world::{PAIR, PATIENCE, Played, World, failed, status};

/// The real seconds a long step works: time for the kit to act on its subject within the step.
const WORK_SECONDS: u64 = 2;
/// A retry delay and a sleep no scenario waits out: only a jump of the clock passes it.
const DELAY_SECONDS: u32 = 3_600;
/// The step timeout of its scenario: longer than a long step works, so only a jump passes it.
const STEP_TIMEOUT_SECONDS: u32 = 30;
/// How long the kit watches a subject that must claim no more.
const DRAIN_WATCH: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    Crash,
    Once,
    LostLease,
    LongStep,
    Retry,
    FinalFailure,
    Sleep,
    Relabel,
    StepTimeout,
    Drain,
    LostAnswer,
    Label,
}

impl Scenario {
    /// Every scenario this binary knows, in the order they run.
    pub const ALL: &[Self] = &[
        Self::Crash,
        Self::Once,
        Self::LostLease,
        Self::LongStep,
        Self::Retry,
        Self::FinalFailure,
        Self::Sleep,
        Self::Relabel,
        Self::StepTimeout,
        Self::Drain,
        Self::LostAnswer,
        Self::Label,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Crash => "crash",
            Self::Once => "once",
            Self::LostLease => "lost-lease",
            Self::LongStep => "long-step",
            Self::Retry => "retry",
            Self::FinalFailure => "final-failure",
            Self::Sleep => "sleep",
            Self::Relabel => "relabel",
            Self::StepTimeout => "step-timeout",
            Self::Drain => "drain",
            Self::LostAnswer => "lost-answer",
            Self::Label => "label",
        }
    }

    /// The release whose protocol it tests.
    pub const fn protocol(self) -> Release {
        match self {
            Self::Relabel => Release::new(0, 5),
            Self::Sleep | Self::StepTimeout => Release::new(0, 6),
            _ => Release::new(0, 4),
        }
    }

    /// The anchor in `docs/protocol.md` of the rule it checks.
    pub const fn rule(self) -> &'static str {
        match self {
            Self::Crash => "#begin-completed",
            Self::Once => "#steps",
            Self::LostLease | Self::Relabel | Self::StepTimeout => "#conflict-lease",
            Self::LongStep => "#lease",
            Self::Retry => "#fail-step-retry",
            Self::FinalFailure => "#fail-step-failed",
            Self::Sleep => "#begin-sleeping",
            Self::Drain => "#unavailable-drain",
            Self::LostAnswer => "#lost-answer",
            Self::Label => "#claim",
        }
    }

    pub const fn expected(self) -> &'static str {
        match self {
            Self::Crash => {
                "after a SIGKILL mid-run, the next execution takes each completed step's recorded \
                 output without reporting the step again, and completes the run"
            }
            Self::Once => {
                "a once step that a SIGKILL left open is not performed again: the next \
                 execution's BeginStep answers its unknown outcome, and the run ends with it"
            }
            Self::LostLease => {
                "an execution frozen past its lease, whose run another claim took, gets Conflict \
                 when it wakes and sends nothing more on that lease; the other completes the run"
            }
            Self::LongStep => {
                "a step that works longer than the lease lasts keeps the lease by Heartbeat, and \
                 the run completes in the same execution"
            }
            Self::Retry => {
                "after FailStep answers retry the subject sends nothing more on that lease; the \
                 run is claimed again once its due time has passed"
            }
            Self::FinalFailure => {
                "a FailStep with final records the failure as the step's outcome, and the \
                 subject ends the run with it by FailRun's failed_step"
            }
            Self::Sleep => {
                "after BeginStep answers sleeping the subject sends nothing more on that lease \
                 and does not release the run; it is claimed again once the sleep is due, and \
                 completes"
            }
            Self::Relabel => {
                "after a relabel mid-run the execution's next call answers Conflict, and the \
                 subject sends nothing more on that lease"
            }
            Self::StepTimeout => {
                "after a step timeout fires mid-step the execution's next call answers Conflict, \
                 and the subject sends nothing more on that lease; the next execution completes \
                 the run"
            }
            Self::Drain => {
                "after a claim answers Unavailable because the engine is stopping, the subject \
                 claims no more, and does not exit with an error"
            }
            Self::LostAnswer => {
                "after the door loses CompleteStep's answer the subject sends the same call \
                 again with the same lease, and does not perform the step again"
            }
            Self::Label => {
                "the subject claims only the name@code pairs IRONFLOWX_FUNCTIONS names: a run \
                 under another code label is never claimed"
            }
        }
    }

    /// Plays the scenario in `world`: what it observed, or the failure.
    pub async fn play(self, world: &mut World) -> Played<String> {
        match self {
            Self::Crash => crash(world).await,
            Self::Once => once(world).await,
            Self::LostLease => lost_lease(world).await,
            Self::LongStep => long_step(world).await,
            Self::Retry => retry(world).await,
            Self::FinalFailure => final_failure(world).await,
            Self::Sleep => sleep(world).await,
            Self::Relabel => relabel(world).await,
            Self::StepTimeout => step_timeout(world).await,
            Self::Drain => drain(world).await,
            Self::LostAnswer => lost_answer(world).await,
            Self::Label => label(world).await,
        }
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

/// The lease text of a run's execution.
fn lease(run: RunId, execution: u32) -> String {
    format!("{run}.{execution}")
}

/// The entry of the begin that told `lease`'s execution to do the work of step `position`.
fn at_work(log: &[Entry], lease: &str, position: u32) -> Option<usize> {
    log.iter().position(|entry| {
        let told_to_run = matches!(
            &entry.answered,
            Some((_, Answered::Begin(Ok(BeginStepResponse::Run { .. }))))
        );
        told_to_run && entry.names(lease) && entry.position() == Some(position)
    })
}

const AT_WORK: &str = "BeginStep of step 1 answered run";

/// The entry of the first call on `lease` that the engine answered `Conflict`.
fn conflicted(log: &[Entry], lease: &str) -> Option<usize> {
    let conflict = |entry: &Entry| entry.refused(lease) == Some(ErrorKind::Conflict);
    log.iter()
        .position(|entry| entry.names(lease) && conflict(entry))
}

/// Whether `lease`'s execution reported an outcome of step `position`.
fn reported(log: &[Entry], lease: &str, position: u32) -> bool {
    log.iter().any(|entry| {
        let report = matches!(entry.asked, Asked::CompleteStep(_) | Asked::FailStep(_));
        report && entry.names(lease) && entry.position() == Some(position)
    })
}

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

/// Whether the run failed with the failure of its step 1.
fn failed_by_step_1(run: &Run) -> bool {
    let step = run.error.as_ref().and_then(|error| error.step.as_ref());
    run.status == RunStatus::Failed && step.is_some_and(|step| step.position == 1)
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
        .seen(begun, PATIENCE, |log| at_work(log, &killed, 2))
        .await?;
    world.subjects[first].kill();
    // The dead execution's lease lapses, and the restarted subject's claim takes the run.
    world.jump(world.lease_seconds(&killed) + 1).await?;
    world.subject().await?;
    let ended = world.ended(run, PATIENCE).await?;
    if world.log.read(|log| reported(log, &lease(run, 2), 1)) {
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
        .seen(AT_WORK, PATIENCE, |log| at_work(log, &killed, 1))
        .await?;
    let marked = world
        .log
        .read(|log| matches!(&log[begun].asked, Asked::Begin(begin) if begin.once));
    if !marked {
        return Err(failed(
            "BeginStep of the script's once step did not send once",
        ));
    }
    world.subjects[first].kill();
    world.jump(world.lease_seconds(&killed) + 1).await?;
    world.subject().await?;
    let ended = world.ended(run, PATIENCE).await?;
    if world.log.read(|log| reported(log, &lease(run, 2), 1)) {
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
        .seen(AT_WORK, PATIENCE, |log| at_work(log, &frozen, 1))
        .await?;
    world.subjects[first].freeze();
    world.jump(world.lease_seconds(&frozen) + 1).await?;
    world.subject().await?;
    let taker = lease(run, 2);
    let taken = "claim of the run by a second subject, once the first one's lease had lapsed";
    world
        .seen(taken, PATIENCE, |log| {
            log.iter().position(|entry| entry.claimed(&taker))
        })
        .await?;
    world.subjects[first].thaw();
    let woken = "call of the first subject on its lost lease answered Conflict";
    let conflict = world
        .seen(woken, PATIENCE, |log| conflicted(log, &frozen))
        .await?;
    world.stops(&frozen, conflict, "Conflict").await?;
    let ended = world.ended(run, PATIENCE).await?;
    completed_with(&ended, "a")?;
    Ok(
        "the first subject woke to Conflict and sent nothing more on its lease; execution 2 \
         completed the run"
            .into(),
    )
}

/// The longest time `lease` went without a renewal, from its claim to its last one.
fn longest_gap(log: &[Entry], lease: &str) -> Duration {
    let claimed = log.iter().find(|entry| entry.claimed(lease));
    let claim = claimed.and_then(Entry::answered_at);
    let renewals = log.iter().filter(|entry| entry.renewed(lease));
    let mut times: Vec<Instant> = claim
        .into_iter()
        .chain(renewals.filter_map(Entry::answered_at))
        .collect();
    times.sort_unstable();
    let gaps = times.windows(2).map(|pair| pair[1] - pair[0]);
    gaps.max().unwrap_or_default()
}

async fn long_step(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    // The lease's length is the subject's to choose: a first run shows it.
    let shows = world.start(&json!([step("a")])).await?;
    world.subject().await?;
    let shown = world.ended(shows, PATIENCE).await?;
    completed_with(&shown, "a")?;
    let length = world.lease_seconds(&lease(shows, 1));
    let work = length + WORK_SECONDS;
    let slow = json!({"name": "a", "output": {"done": "a"}, "work_seconds": work});
    let run = world.start(&json!([slow])).await?;
    let held = lease(run, 1);
    world
        .seen(AT_WORK, PATIENCE, |log| at_work(log, &held, 1))
        .await?;
    let lasts = Duration::from_secs(length);
    let beat = |entry: &Entry| entry.is_heartbeat() && entry.renewed(&held);
    let renewal = "Heartbeat that renews the lease while the step works";
    world
        .seen(renewal, lasts, |log| log.iter().any(beat).then_some(()))
        .await?;
    let ended = world
        .ended(run, Duration::from_secs(work) + PATIENCE)
        .await?;
    let (beats, gap) = world.log.read(|log| {
        let beats = log.iter().filter(|entry| beat(entry)).count();
        (beats, longest_gap(log, &held))
    });
    if gap > lasts {
        let gap = gap.as_secs_f64();
        let observed = format!("{gap:.1} s passed between two renewals of a lease of {length} s");
        return Err(failed(observed));
    }
    completed_with(&ended, "a")?;
    if ended.execution != 1 {
        let observed = format!("the run completed in execution {}, not 1", ended.execution);
        return Err(failed(observed));
    }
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
            let report = |e: &Entry| matches!(e.asked, Asked::FailStep(_)) && e.names(&first);
            log.iter().position(|e| report(e) && e.answered.is_some())
        })
        .await?;
    let (delay, retried) = world.log.read(|log| {
        let delay = match &log[failure].asked {
            Asked::FailStep(report) => report.retry_after_seconds,
            _ => None,
        };
        let retried = matches!(
            &log[failure].answered,
            Some((_, Answered::FailStep(Ok(FailStepResponse::Retry { .. }))))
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
    world.stops(&first, failure, "retry").await?;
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
    if !failed_by_step_1(&ended) || ended.steps != 1 {
        let observed = format!(
            "the run ended {} with {} steps begun, not failed by step 1's final failure before \
             step 2 began",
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
            log.iter().position(|entry| {
                let sleeping = matches!(
                    &entry.answered,
                    Some((_, Answered::Begin(Ok(BeginStepResponse::Sleeping { .. }))))
                );
                sleeping && entry.names(&first)
            })
        })
        .await?;
    world.stops(&first, slept, "sleeping").await?;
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
        .seen(AT_WORK, PATIENCE, |log| at_work(log, &first, 1))
        .await?;
    world.relabel(run, "v2").await?;
    let refused = "call of the subject on the lease the relabel ended answered Conflict";
    let conflict = world
        .seen(refused, PATIENCE, |log| conflicted(log, &first))
        .await?;
    world.stops(&first, conflict, "Conflict").await?;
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
        .seen(AT_WORK, PATIENCE, |log| at_work(log, &first, 1))
        .await?;
    // Frozen across the jump, so that no call of it lands between the jump and the fire. The
    // timeout fires only once the lease's length has passed too.
    world.subjects[subject].freeze();
    let past = u64::from(STEP_TIMEOUT_SECONDS).max(world.lease_seconds(&first));
    world.jump(past + 1).await?;
    world.subjects[subject].thaw();
    let refused = "call of the subject on the lease whose step timed out answered Conflict";
    let conflict = world
        .seen(refused, PATIENCE, |log| conflicted(log, &first))
        .await?;
    world.stops(&first, conflict, "Conflict").await?;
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
    let claim = |entry: &Entry| matches!(entry.asked, Asked::Claim(_));
    world
        .seen("ClaimRun", PATIENCE, |log| {
            log.iter().any(claim).then_some(())
        })
        .await?;
    world.drain();
    let stopping = "ClaimRun answered Unavailable by the drain";
    let refused = world
        .seen(stopping, PATIENCE, |log| {
            // A claim names no lease: the refusal is the call's own.
            let unavailable = |entry: &Entry| entry.refused("") == Some(ErrorKind::Unavailable);
            log.iter()
                .position(|entry| claim(entry) && unavailable(entry))
        })
        .await?;
    let again = world
        .watch(DRAIN_WATCH, |log| {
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
    let exit = world.subjects[subject].exited();
    if let Some(status) = exit.filter(|status| !status.success()) {
        return Err(failed(format!(
            "the subject exited on the drain with {status}"
        )));
    }
    let then = if exit.is_some() { "exited 0" } else { "ran on" };
    let watched = DRAIN_WATCH.as_secs();
    Ok(format!(
        "after the drain's Unavailable the subject sent no claim in {watched} s, and {then}"
    ))
}

async fn lost_answer(world: &mut World) -> Played<String> {
    world.put("v1", PutFunctionRequest::default()).await?;
    world.lose_reply(Operation::CompleteStep);
    let run = world.start(&json!([step("a"), step("b")])).await?;
    world.subject().await?;
    let held = lease(run, 1);
    let lost = world
        .seen("CompleteStep of step 1", PATIENCE, |log| {
            let report = |e: &Entry| matches!(e.asked, Asked::CompleteStep(_)) && e.names(&held);
            log.iter().position(|e| report(e) && e.answered.is_some())
        })
        .await?;
    // What the code does next on the lease: the same call again, or something else.
    let next = "call of the subject on its lease after the answer it lost";
    let (same, operation) = world
        .seen(next, PATIENCE, |log| {
            let later = log.iter().skip(lost + 1);
            let sent = later
                .into_iter()
                .find(|e| e.names(&held) && !e.is_heartbeat())?;
            Some((sent.asked == log[lost].asked, sent.operation()))
        })
        .await?;
    if !same {
        let sent = match operation {
            "CompleteStep" => "another CompleteStep",
            other => other,
        };
        let observed = format!(
            "after its CompleteStep's answer was lost the subject sent {sent}, not it again"
        );
        return Err(failed(observed));
    }
    let ended = world.ended(run, PATIENCE).await?;
    completed_with(&ended, "b")?;
    if ended.execution != 1 {
        let observed = format!("the run completed in execution {}, not 1", ended.execution);
        return Err(failed(observed));
    }
    Ok(
        "the subject sent the lost CompleteStep again, unchanged, and execution 1 completed the \
         run"
        .into(),
    )
}

async fn label(world: &mut World) -> Played<String> {
    // A run keeps the label its function had when it was created.
    world.put("v2", PutFunctionRequest::default()).await?;
    let other = world.start(&json!([step("a")])).await?;
    world.put("v1", PutFunctionRequest::default()).await?;
    let own = world.start(&json!([step("a")])).await?;
    world.subject().await?;
    let ended = world.ended(own, PATIENCE).await?;
    completed_with(&ended, "a")?;
    let named = world.log.read(|log| {
        log.iter().find_map(|entry| match &entry.asked {
            Asked::Claim(claim) if claim.functions != [PAIR] => Some(claim.functions.join(",")),
            _ => None,
        })
    });
    if let Some(named) = named {
        let observed = format!("a ClaimRun named {named}, when IRONFLOWX_FUNCTIONS is {PAIR}");
        return Err(failed(observed));
    }
    if world.run(other).await?.execution != 0 {
        return Err(failed("the run under the code label v2 was claimed"));
    }
    Ok(format!(
        "the subject claimed {PAIR} alone and completed its run; the run under v2 stayed queued"
    ))
}
