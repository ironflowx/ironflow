//! The kit's log of the calls: what each subject asked the engine's `ExecutionService` and what
//! it was answered, in the order the calls arrived, and what one execution's calls show.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ironflowx_core::{ErrorKind, KeyId, Lease, Timestamp};
use ironflowx_operations::{Engine, key_id};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, CreatedKey, EmitBatchRequest,
    EmitBatchResponse, EmitRequest, EmitResponse, Environment, Event, EventPage, ExplainRunRequest,
    Explanation, FailRunRequest, FailRunResponse, FailStepRequest, FailStepResponse,
    ForkRunRequest, ForkRunResponse, Function, FunctionPage, GetEventRequest, GetFunctionRequest,
    GetRunJournalRequest, GetRunRequest, HeartbeatRequest, HeartbeatResponse, KeyPage,
    ListEnvironmentsRequest, ListEventsRequest, ListFunctionsRequest, ListKeysRequest,
    ListRunsRequest, OpError, Operation, Operations, PutFunctionRequest, PutFunctionResponse,
    RelabelRunRequest, RelabelRunResponse, ReleaseRunRequest, RevokeKeyRequest, Run, RunEnd,
    RunJournal, RunPage, StartRunRequest, StartRunResponse, Whoami, WhoamiRequest,
};
use tokio::sync::watch;

/// How late a call may arrive that was on its way when another call's answer ended its execution.
const GRACE: Duration = Duration::from_millis(500);
/// The length of the lease of a claim that names none.
const DEFAULT_LEASE_SECONDS: u32 = 60;

/// An execution call as a subject sent it, under its operation's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    ClaimRun(ClaimRunRequest),
    BeginStep(BeginStepRequest),
    CompleteStep(CompleteStepRequest),
    FailStep(FailStepRequest),
    CompleteRun(CompleteRunRequest),
    FailRun(FailRunRequest),
    Heartbeat(HeartbeatRequest),
    ReleaseRun(ReleaseRunRequest),
}

/// What the engine answered it: the refusal's kind, or the answer when a scenario reads it.
#[derive(Debug, Clone)]
pub enum Answered {
    Refused(ErrorKind),
    ClaimRun(Option<Claim>),
    BeginStep(BeginStepResponse),
    FailStep(FailStepResponse),
    Heartbeat(HeartbeatResponse),
    /// An answer no scenario reads.
    Other,
}

/// The engine's answer to a call, and when it gave it.
#[derive(Debug, Clone)]
pub struct Answer {
    pub at: Instant,
    pub answered: Answered,
}

/// One call of a subject.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The key that sent it: each subject has its own.
    pub by: Option<KeyId>,
    pub operation: Operation,
    pub received: Instant,
    pub asked: Asked,
    /// Absent while the engine has not answered, and for good when the caller went away first.
    pub answer: Option<Answer>,
}

/// An operation's name, as the proto has it.
pub fn name(operation: Operation) -> &'static str {
    let rpc = operation.rpc();
    rpc.rsplit_once('/').map_or(rpc, |(_, name)| name)
}

impl Entry {
    /// Whether the call names the lease whose text is `lease`.
    fn names(&self, lease: &str) -> bool {
        match &self.asked {
            Asked::ClaimRun(_) => false,
            Asked::BeginStep(r) => r.lease == lease,
            Asked::CompleteStep(r) => r.lease == lease,
            Asked::FailStep(r) => r.lease == lease,
            Asked::CompleteRun(r) => r.lease == lease,
            Asked::FailRun(r) => r.lease == lease,
            Asked::Heartbeat(r) => r.leases.iter().any(|l| l == lease),
            Asked::ReleaseRun(r) => r.lease == lease,
        }
    }

    /// The step position a step call names.
    const fn position(&self) -> Option<u32> {
        match &self.asked {
            Asked::BeginStep(r) => Some(r.position),
            Asked::CompleteStep(r) => Some(r.position),
            Asked::FailStep(r) => Some(r.position),
            _ => None,
        }
    }

    /// A heartbeat runs beside the calls of the code, which follow one another.
    pub const fn is_heartbeat(&self) -> bool {
        matches!(self.operation, Operation::Heartbeat)
    }

    /// What the engine answered, if it has.
    pub fn answered(&self) -> Option<&Answered> {
        self.answer.as_ref().map(|answer| &answer.answered)
    }

    /// When the engine answered, if it has.
    pub fn answered_at(&self) -> Option<Instant> {
        self.answer.as_ref().map(|answer| answer.at)
    }

    /// The kind of the call's own refusal.
    pub fn refusal(&self) -> Option<ErrorKind> {
        match self.answered() {
            Some(Answered::Refused(kind)) => Some(*kind),
            _ => None,
        }
    }

    /// The claim this call was answered with.
    fn claim(&self) -> Option<&Claim> {
        match self.answered() {
            Some(Answered::ClaimRun(Some(claim))) => Some(claim),
            _ => None,
        }
    }

    /// The kind of the refusal the call met about `lease`: its own, or, in a heartbeat, the one
    /// of that lease's result.
    fn refused(&self, lease: &str) -> Option<ErrorKind> {
        if let (Asked::Heartbeat(asked), Some(Answered::Heartbeat(answer))) =
            (&self.asked, self.answered())
        {
            let at = asked.leases.iter().position(|l| l == lease)?;
            return answer.results.get(at)?.as_ref().err().map(|e| e.kind);
        }
        self.refusal()
    }

    /// Whether the engine took the call and it renewed `lease`: a heartbeat's renewal of it, or
    /// a begin or an outcome the engine accepted.
    fn renewed(&self, lease: &str) -> bool {
        let renewing = matches!(
            self.operation,
            Operation::BeginStep
                | Operation::CompleteStep
                | Operation::FailStep
                | Operation::Heartbeat
        );
        renewing && self.names(lease) && self.answer.is_some() && self.refused(lease).is_none()
    }
}

/// The calls of one execution of a run, among all the log holds: the claim that began it, and
/// those that name its lease. A place it answers is the entry's place in the whole log.
pub struct Execution<'a> {
    entries: &'a [Entry],
    /// The lease's text, as the calls carry it.
    lease: String,
}

impl<'a> Execution<'a> {
    pub fn of(entries: &'a [Entry], lease: Lease) -> Self {
        Self {
            entries,
            lease: lease.to_string(),
        }
    }

    /// The place of its first call that `is` what a scenario looks for.
    pub fn position(&self, is: impl Fn(&Entry) -> bool) -> Option<usize> {
        let found = |entry: &Entry| entry.names(&self.lease) && is(entry);
        self.entries.iter().position(found)
    }

    /// The place of the claim that began it.
    pub fn claimed(&self) -> Option<usize> {
        let began = |claim: &Claim| claim.lease.to_string() == self.lease;
        let claimed = |entry: &Entry| entry.claim().is_some_and(began);
        self.entries.iter().position(claimed)
    }

    /// The length, in seconds, of the lease its claim asked for.
    pub fn lease_seconds(&self) -> u64 {
        let asked = match self.claimed().map(|at| &self.entries[at].asked) {
            Some(Asked::ClaimRun(claim)) => claim.lease_seconds,
            _ => None,
        };
        asked.unwrap_or(DEFAULT_LEASE_SECONDS).into()
    }

    /// How often, in seconds, its claim told the subject to renew the lease.
    pub fn renew_after_seconds(&self) -> u64 {
        let claim = self.claimed().and_then(|at| self.entries[at].claim());
        let seconds = claim.map_or(DEFAULT_LEASE_SECONDS / 3, |claim| claim.renew_after_seconds);
        seconds.into()
    }

    /// The place of the begin that told it to do the work of step `position`.
    pub fn at_work(&self, position: u32) -> Option<usize> {
        self.position(|entry| {
            let told_to_run = matches!(
                entry.answered(),
                Some(Answered::BeginStep(BeginStepResponse::Run { .. }))
            );
            told_to_run && entry.position() == Some(position)
        })
    }

    /// The place of its first call of `operation` that the engine has answered.
    pub fn answered(&self, operation: Operation) -> Option<usize> {
        self.position(|entry| entry.operation == operation && entry.answer.is_some())
    }

    /// The place of its first call that the engine answered `Conflict`.
    pub fn conflicted(&self) -> Option<usize> {
        self.position(|entry| entry.refused(&self.lease) == Some(ErrorKind::Conflict))
    }

    /// Whether it reported an outcome of step `position`.
    pub fn reported(&self, position: u32) -> bool {
        let report = |entry: &Entry| {
            matches!(
                entry.operation,
                Operation::CompleteStep | Operation::FailStep
            )
        };
        self.position(|entry| report(entry) && entry.position() == Some(position))
            .is_some()
    }

    /// How many heartbeats renewed its lease.
    pub fn renewing_heartbeats(&self) -> usize {
        let renewing = |entry: &&Entry| entry.is_heartbeat() && entry.renewed(&self.lease);
        self.entries.iter().filter(renewing).count()
    }

    /// The longest time its lease went without a renewal, from its claim to its last one.
    pub fn longest_gap(&self) -> Duration {
        let claim = self.claimed().and_then(|at| self.entries[at].answered_at());
        let renewals = self.entries.iter().filter(|e| e.renewed(&self.lease));
        let mut times: Vec<Instant> = claim
            .into_iter()
            .chain(renewals.filter_map(Entry::answered_at))
            .collect();
        times.sort_unstable();
        let gaps = times.windows(2).map(|pair| pair[1] - pair[0]);
        gaps.max().unwrap_or_default()
    }

    /// Its first call that a subject sent after the answer of entry `over` ended it. The code's
    /// calls follow one another, and a heartbeat runs beside them: a call of the other kind than
    /// the one answered may have been on its way, so it counts only when it arrived `GRACE`
    /// after that answer.
    pub fn after(&self, over: usize) -> Option<&'a Entry> {
        let ended = self.entries[over].answered_at()?;
        let beside = self.entries[over].is_heartbeat();
        self.entries.iter().enumerate().find_map(|(at, entry)| {
            let after = if entry.is_heartbeat() == beside {
                ended
            } else {
                ended + GRACE
            };
            (at != over && entry.names(&self.lease) && entry.received > after).then_some(entry)
        })
    }

    /// The next call of its code, a heartbeat being none, after entry `after`.
    pub fn next_of_code(&self, after: usize) -> Option<&'a Entry> {
        let later = self.entries.iter().skip(after + 1);
        later
            .into_iter()
            .find(|entry| entry.names(&self.lease) && !entry.is_heartbeat())
    }
}

/// The calls so far, and a signal each time one arrives or is answered.
pub struct Log {
    entries: Mutex<Vec<Entry>>,
    changes: watch::Sender<()>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            changes: watch::Sender::new(()),
        }
    }
}

impl Log {
    /// Reads the calls so far.
    pub fn read<T>(&self, read: impl FnOnce(&[Entry]) -> T) -> T {
        read(&self.entries.lock().expect("no reader panics"))
    }

    /// Reads the calls so far of the execution that holds `lease`.
    pub fn execution<T>(&self, lease: Lease, read: impl FnOnce(&Execution<'_>) -> T) -> T {
        self.read(|entries| read(&Execution::of(entries, lease)))
    }

    /// Resolves at the next change after it was taken: take it before the read it guards.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    fn asked(&self, call: &Call, operation: Operation, asked: Asked) -> usize {
        let mut entries = self.entries.lock().expect("no reader panics");
        entries.push(Entry {
            by: call.key().and_then(key_id),
            operation,
            received: Instant::now(),
            asked,
            answer: None,
        });
        self.changes.send_replace(());
        entries.len() - 1
    }

    fn answered(&self, index: usize, answered: Answered) {
        let mut entries = self.entries.lock().expect("no reader panics");
        entries[index].answer = Some(Answer {
            at: Instant::now(),
            answered,
        });
        self.changes.send_replace(());
    }
}

/// The engine behind the kit's door: an `Operations` that writes each execution call it carries,
/// and its answer, to the log.
pub struct Recorded {
    engine: Arc<Engine>,
    log: Arc<Log>,
}

impl Recorded {
    pub const fn new(engine: Arc<Engine>, log: Arc<Log>) -> Self {
        Self { engine, log }
    }
}

/// Carries one call to the engine: an execution method's with its entry in the log, and any
/// other method's as it is. The log keeps an answer that a scenario reads.
macro_rules! carry {
    (@logged $keep:ident $method:ident $operation:ident, $recorded:expr, $call:expr,
        $request:expr) => {{
        let asked = Asked::$operation($request.clone());
        let entry = $recorded.log.asked($call, Operation::$operation, asked);
        let answer = $recorded.engine.$method($call, $request).await;
        let answered = match &answer {
            Ok(answer) => carry!(@answered $keep $operation, answer),
            Err(error) => Answered::Refused(error.kind),
        };
        $recorded.log.answered(entry, answered);
        answer
    }};
    (@answered read $operation:ident, $answer:expr) => {
        Answered::$operation($answer.clone())
    };
    (@answered unread $operation:ident, $answer:expr) => {{
        let _ = $answer;
        Answered::Other
    }};
    (claim_run $($call:tt)*) => { carry!(@logged read claim_run $($call)*) };
    (begin_step $($call:tt)*) => { carry!(@logged read begin_step $($call)*) };
    (complete_step $($call:tt)*) => { carry!(@logged unread complete_step $($call)*) };
    (fail_step $($call:tt)*) => { carry!(@logged read fail_step $($call)*) };
    (complete_run $($call:tt)*) => { carry!(@logged unread complete_run $($call)*) };
    (fail_run $($call:tt)*) => { carry!(@logged unread fail_run $($call)*) };
    (heartbeat $($call:tt)*) => { carry!(@logged read heartbeat $($call)*) };
    (release_run $($call:tt)*) => { carry!(@logged unread release_run $($call)*) };
    ($method:ident $operation:ident, $recorded:expr, $call:expr, $request:expr) => {
        $recorded.engine.$method($call, $request).await
    };
}

macro_rules! recorded_operations {
    ($(
        $service:ident {
            $($method:ident $operation:ident: $request:ty | wire::$wire_request:ident
                => $response:ty | $wire_response:ident,
                scope $scope:ident, $effect:ident;)*
        }
    )*) => {
        impl Operations for Recorded {
            $($(
                async fn $method(
                    &self,
                    call: &Call,
                    request: $request,
                ) -> Result<$response, OpError> {
                    carry!($method $operation, self, call, request)
                }
            )*)*
        }
    };
}

ironflowx_proto::for_each_operation!(recorded_operations);

#[cfg(test)]
mod tests {
    use ironflowx_core::RunId;

    use super::*;

    fn lease(execution: u32) -> Lease {
        let run: RunId = "0190b5f0-0000-7000-8000-000000000001".parse().unwrap();
        Lease { run, execution }
    }

    fn entry(asked: Asked, operation: Operation, received: Instant, at: Option<Instant>) -> Entry {
        Entry {
            by: None,
            operation,
            received,
            asked,
            answer: at.map(|at| Answer {
                at,
                answered: Answered::Refused(ErrorKind::Conflict),
            }),
        }
    }

    fn complete(lease: Lease, received: Instant, answered: Option<Instant>) -> Entry {
        let request = CompleteStepRequest {
            lease: lease.to_string(),
            position: 1,
            output: None,
        };
        let asked = Asked::CompleteStep(request);
        entry(asked, Operation::CompleteStep, received, answered)
    }

    fn begin(lease: Lease, received: Instant) -> Entry {
        let request = BeginStepRequest {
            lease: lease.to_string(),
            position: 2,
            name: "b".into(),
            ..BeginStepRequest::default()
        };
        entry(
            Asked::BeginStep(request),
            Operation::BeginStep,
            received,
            None,
        )
    }

    fn heartbeat(lease: Lease, received: Instant) -> Entry {
        let request = HeartbeatRequest {
            leases: vec![lease.to_string()],
        };
        entry(
            Asked::Heartbeat(request),
            Operation::Heartbeat,
            received,
            None,
        )
    }

    fn after(entries: &[Entry], over: usize) -> Option<&'static str> {
        let sent = Execution::of(entries, lease(1)).after(over);
        sent.map(|entry| name(entry.operation))
    }

    #[test]
    fn a_call_of_the_code_after_the_answer_that_ended_the_execution_is_found() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let entries = [
            complete(lease(1), at(0), Some(at(10))),
            begin(lease(1), at(11)),
        ];
        assert_eq!(after(&entries, 0), Some("BeginStep"));
    }

    #[test]
    fn a_heartbeat_on_its_way_when_the_code_was_answered_is_not() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let on_its_way = [
            complete(lease(1), at(0), Some(at(10))),
            heartbeat(lease(1), at(200)),
        ];
        assert_eq!(after(&on_its_way, 0), None);
        let sent_later = [
            complete(lease(1), at(0), Some(at(10))),
            heartbeat(lease(1), at(3_000)),
        ];
        assert_eq!(after(&sent_later, 0), Some("Heartbeat"));
    }

    #[test]
    fn calls_before_the_answer_and_on_other_leases_are_not() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let entries = [
            begin(lease(1), at(0)),
            complete(lease(1), at(5), Some(at(10))),
            begin(lease(2), at(20)),
            complete(lease(2), at(30), None),
        ];
        assert_eq!(after(&entries, 1), None);
    }

    #[test]
    fn an_operation_is_named_as_the_proto_names_it() {
        assert_eq!(name(Operation::ReleaseRun), "ReleaseRun");
    }
}
