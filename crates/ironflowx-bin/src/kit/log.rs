//! The kit's log of the calls: what each subject asked the engine's `ExecutionService` and what
//! it was answered, in the order the calls arrived.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use ironflowx_core::{ErrorKind, KeyId, Timestamp};
use ironflowx_operations::key_id;
use ironflowx_proto::*;
use tokio::sync::watch;

/// An execution call as a subject sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Claim(ClaimRunRequest),
    Begin(BeginStepRequest),
    CompleteStep(CompleteStepRequest),
    FailStep(FailStepRequest),
    CompleteRun(CompleteRunRequest),
    FailRun(FailRunRequest),
    Heartbeat(HeartbeatRequest),
    Release(ReleaseRunRequest),
}

/// What the engine answered it.
#[derive(Debug, Clone)]
pub enum Answered {
    Claim(Result<Option<Claim>, OpError>),
    Begin(Result<BeginStepResponse, OpError>),
    CompleteStep(Result<CompleteStepResponse, OpError>),
    FailStep(Result<FailStepResponse, OpError>),
    CompleteRun(Result<RunEnd, OpError>),
    FailRun(Result<FailRunResponse, OpError>),
    Heartbeat(Result<HeartbeatResponse, OpError>),
    Release(Result<Timestamp, OpError>),
}

/// One call of a subject.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The key that sent it: each subject has its own.
    pub by: Option<KeyId>,
    pub received: Instant,
    pub asked: Asked,
    /// Absent while the engine has not answered, and for good when the caller went away first.
    pub answered: Option<(Instant, Answered)>,
}

impl Entry {
    /// The operation's name, as the proto has it.
    pub const fn operation(&self) -> &'static str {
        match self.asked {
            Asked::Claim(_) => "ClaimRun",
            Asked::Begin(_) => "BeginStep",
            Asked::CompleteStep(_) => "CompleteStep",
            Asked::FailStep(_) => "FailStep",
            Asked::CompleteRun(_) => "CompleteRun",
            Asked::FailRun(_) => "FailRun",
            Asked::Heartbeat(_) => "Heartbeat",
            Asked::Release(_) => "ReleaseRun",
        }
    }

    /// Whether the call names `lease`.
    pub fn names(&self, lease: &str) -> bool {
        match &self.asked {
            Asked::Claim(_) => false,
            Asked::Begin(r) => r.lease == lease,
            Asked::CompleteStep(r) => r.lease == lease,
            Asked::FailStep(r) => r.lease == lease,
            Asked::CompleteRun(r) => r.lease == lease,
            Asked::FailRun(r) => r.lease == lease,
            Asked::Heartbeat(r) => r.leases.iter().any(|l| l == lease),
            Asked::Release(r) => r.lease == lease,
        }
    }

    /// The step position a step call names.
    pub const fn position(&self) -> Option<u32> {
        match &self.asked {
            Asked::Begin(r) => Some(r.position),
            Asked::CompleteStep(r) => Some(r.position),
            Asked::FailStep(r) => Some(r.position),
            _ => None,
        }
    }

    /// A heartbeat runs beside the calls of the code, which follow one another.
    pub const fn is_heartbeat(&self) -> bool {
        matches!(self.asked, Asked::Heartbeat(_))
    }

    /// When the engine answered, if it has.
    pub fn answered_at(&self) -> Option<Instant> {
        self.answered.as_ref().map(|(at, _)| *at)
    }

    /// The claim this call was answered with.
    pub const fn claim(&self) -> Option<&Claim> {
        match &self.answered {
            Some((_, Answered::Claim(Ok(Some(claim))))) => Some(claim),
            _ => None,
        }
    }

    /// Whether this call was answered with the claim that began `lease`.
    pub fn claimed(&self, lease: &str) -> bool {
        self.claim()
            .is_some_and(|claim| claim.lease.to_string() == lease)
    }

    /// The kind of the refusal the call met about `lease`: its own, or, in a heartbeat, the one
    /// of that lease's result.
    pub fn refused(&self, lease: &str) -> Option<ErrorKind> {
        let (_, answered) = self.answered.as_ref()?;
        let refusal = match (&self.asked, answered) {
            (Asked::Heartbeat(asked), Answered::Heartbeat(Ok(answer))) => {
                let at = asked.leases.iter().position(|l| l == lease)?;
                answer.results.get(at)?.as_ref().err()
            }
            (_, Answered::Claim(answer)) => answer.as_ref().err(),
            (_, Answered::Begin(answer)) => answer.as_ref().err(),
            (_, Answered::CompleteStep(answer)) => answer.as_ref().err(),
            (_, Answered::FailStep(answer)) => answer.as_ref().err(),
            (_, Answered::CompleteRun(answer)) => answer.as_ref().err(),
            (_, Answered::FailRun(answer)) => answer.as_ref().err(),
            (_, Answered::Heartbeat(answer)) => answer.as_ref().err(),
            (_, Answered::Release(answer)) => answer.as_ref().err(),
        };
        refusal.map(|e| e.kind)
    }

    /// Whether the engine took the call and it renewed `lease`: a heartbeat's renewal of it, or
    /// a begin or an outcome the engine accepted.
    pub fn renewed(&self, lease: &str) -> bool {
        let renewing = matches!(
            self.asked,
            Asked::Begin(_) | Asked::CompleteStep(_) | Asked::FailStep(_) | Asked::Heartbeat(_)
        );
        renewing && self.names(lease) && self.answered.is_some() && self.refused(lease).is_none()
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

    /// Resolves at the next change after it was taken: take it before the read it guards.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    fn asked(&self, call: &Call, asked: Asked) -> usize {
        let mut entries = self.entries.lock().expect("no reader panics");
        entries.push(Entry {
            by: call.key().and_then(key_id),
            received: Instant::now(),
            asked,
            answered: None,
        });
        self.changes.send_replace(());
        entries.len() - 1
    }

    fn answered(&self, index: usize, answered: Answered) {
        let mut entries = self.entries.lock().expect("no reader panics");
        entries[index].answered = Some((Instant::now(), answered));
        self.changes.send_replace(());
    }
}

/// An `Operations` that writes each execution call it carries, and its answer, to the log.
pub struct Recorded<O> {
    inner: Arc<O>,
    log: Arc<Log>,
}

impl<O> Recorded<O> {
    pub const fn new(inner: Arc<O>, log: Arc<Log>) -> Self {
        Self { inner, log }
    }
}

/// Carries one call to the engine: an execution method's with its entry in the log, and any
/// other method's as it is.
macro_rules! carry {
    (@logged $asked:ident, $method:ident, $recorded:expr, $call:expr, $request:expr) => {{
        let entry = $recorded.log.asked($call, Asked::$asked($request.clone()));
        let answer = $recorded.inner.$method($call, $request).await;
        $recorded.log.answered(entry, Answered::$asked(answer.clone()));
        answer
    }};
    (claim_run, $($call:tt)*) => { carry!(@logged Claim, claim_run, $($call)*) };
    (begin_step, $($call:tt)*) => { carry!(@logged Begin, begin_step, $($call)*) };
    (complete_step, $($call:tt)*) => { carry!(@logged CompleteStep, complete_step, $($call)*) };
    (fail_step, $($call:tt)*) => { carry!(@logged FailStep, fail_step, $($call)*) };
    (complete_run, $($call:tt)*) => { carry!(@logged CompleteRun, complete_run, $($call)*) };
    (fail_run, $($call:tt)*) => { carry!(@logged FailRun, fail_run, $($call)*) };
    (heartbeat, $($call:tt)*) => { carry!(@logged Heartbeat, heartbeat, $($call)*) };
    (release_run, $($call:tt)*) => { carry!(@logged Release, release_run, $($call)*) };
    ($method:ident, $recorded:expr, $call:expr, $request:expr) => {
        $recorded.inner.$method($call, $request).await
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
        impl<O: Operations> Operations for Recorded<O> {
            $($(
                async fn $method(
                    &self,
                    call: &Call,
                    request: $request,
                ) -> Result<$response, OpError> {
                    carry!($method, self, call, request)
                }
            )*)*
        }
    };
}

for_each_operation!(recorded_operations);
