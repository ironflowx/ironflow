//! A kit subject as a process: started under the kit subject contract, and acted on by signal.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ironflowx_core::{KeyId, Secret};
use ironflowx_operations::key_id;
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, kill_process, kill_process_group, waitid,
};

/// How long a subject has to exit after SIGTERM before the kit kills it.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// One process of the subject's command, the leader of its own process group, so that a signal
/// reaches the processes it starts too.
pub struct Subject {
    child: Child,
    /// The key it was given: the kit's log names its calls by it.
    pub key: KeyId,
    /// Set once it has exited and been reaped. Until then its process ID is its own, and its
    /// group's, so a signal reaches nothing else.
    exited: Option<ExitStatus>,
    /// The kit ended it, so its exit is no fault of its own.
    pub ended_by_kit: bool,
    /// The kit froze it and has not woken it since.
    frozen: bool,
}

impl Subject {
    /// Starts `command` with the three variables of the contract (A1), `key` a key the kit's
    /// engine made for this process. Its stdout goes to the kit's stderr, beside its own: the
    /// kit's stdout holds only the kit's lines.
    pub fn start(
        command: &[OsString],
        url: &str,
        key: &Secret,
        functions: &str,
    ) -> io::Result<Self> {
        let (program, arguments) = command.split_first().expect("clap requires a command");
        let child = Command::new(program)
            .args(arguments)
            .env("IRONFLOWX_URL", url)
            .env("IRONFLOWX_KEY", key.expose())
            .env("IRONFLOWX_FUNCTIONS", functions)
            .stdin(Stdio::null())
            .stdout(io::stderr())
            .process_group(0)
            .spawn()?;
        Ok(Self {
            child,
            key: key_id(key).expect("the engine made the key"),
            exited: None,
            ended_by_kit: false,
            frozen: false,
        })
    }

    fn signal(&self, signal: Signal, group: bool) {
        if self.exited.is_some() {
            return;
        }
        let pid = Pid::from_child(&self.child);
        // It may have exited already: there is then nothing to signal.
        let _ = if group {
            kill_process_group(pid, signal)
        } else {
            kill_process(pid, signal)
        };
    }

    /// Kills whatever is left of its group, then reaps it.
    fn reap(&mut self) -> Option<ExitStatus> {
        self.signal(Signal::KILL, true);
        if self.exited.is_none() {
            self.exited = self.child.wait().ok();
        }
        self.exited
    }

    /// Its exit status, once it has exited; none while it runs. As `Child::try_wait`, this
    /// collects an exit it finds: it then kills what the subject started, and reaps it.
    pub fn try_wait(&mut self) -> Option<ExitStatus> {
        if self.exited.is_none() {
            // Looked at without reaping it, so that the group is still its own to kill.
            let peek = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            let pid = Pid::from_child(&self.child);
            // Only an exit: macOS also reports a frozen process here.
            let gone = |s: rustix::process::WaitIdStatus| s.exited() || s.killed() || s.dumped();
            if matches!(waitid(WaitId::Pid(pid), peek), Ok(Some(status)) if gone(status)) {
                self.reap();
            }
        }
        self.exited
    }

    /// A crash: SIGKILL to it and every process it started.
    pub fn kill(&mut self) {
        if self.try_wait().is_none() {
            self.ended_by_kit = true;
            self.reap();
        }
    }

    /// SIGSTOP: it and every process it started stand still until [`Self::thaw`].
    pub fn freeze(&mut self) {
        self.signal(Signal::STOP, true);
        self.frozen = true;
    }

    /// SIGCONT, after [`Self::freeze`].
    pub fn thaw(&mut self) {
        self.signal(Signal::CONT, true);
        self.frozen = false;
    }

    /// The contract's stop: SIGTERM to the subject alone, which ends what it started. Its exit
    /// status, or none when it had not exited by the limit and the kit killed it.
    ///
    /// Only a subject the kit froze is woken. A subject may freeze its own processes to end them
    /// in order, as `examples/executor.sh` does, and a SIGCONT to its group would wake them under
    /// it: on macOS that executor then died of SIGHUP now and then (ironflow#77).
    pub async fn stop(&mut self) -> Option<ExitStatus> {
        if let Some(status) = self.try_wait() {
            return Some(status);
        }
        self.ended_by_kit = true;
        self.signal(Signal::TERM, false);
        if self.frozen {
            // It takes the signal only once it runs again.
            self.thaw();
        }
        let limit = Instant::now() + STOP_LIMIT;
        while Instant::now() < limit {
            if let Some(status) = self.try_wait() {
                return Some(status);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.reap();
        None
    }
}

impl Drop for Subject {
    fn drop(&mut self) {
        self.reap();
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ironflowx_operations::generate_seed;

    use super::*;

    /// Starts `script` under `sh`, with `dir` as its `$1`, and returns once it has written
    /// `ready` there: its trap is then set.
    async fn started(script: &str, dir: &Path) -> Subject {
        let command = ["sh", "-c", script, "sh"].map(OsString::from);
        let command = [&command[..], &[dir.as_os_str().to_owned()]].concat();
        let (_, key) = generate_seed();
        let subject = Subject::start(&command, "http://127.0.0.1:1", &key, "kit@v1").unwrap();
        let limit = Instant::now() + Duration::from_secs(10);
        while !dir.join("ready").exists() {
            assert!(Instant::now() < limit, "the subject did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        subject
    }

    /// The subject here holds a process of its own frozen, as `examples/executor.sh` holds the
    /// ones it is ending. On SIGTERM it waits for a SIGCONT that came with the signal to land,
    /// and exits 0 only if that process is frozen still.
    #[tokio::test]
    async fn stop_sends_a_subject_the_kit_did_not_freeze_sigterm_alone() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"
            sleep 30 &
            child=$!
            kill -STOP "$child"
            trap 'sleep 0.3
                case $(ps -o stat= -p "$child") in T*) kill -KILL "$child"; exit 0 ;; esac
                exit 7' TERM
            : >"$1/ready"
            while :; do sleep 0.05; done
        "#;
        let mut subject = started(script, dir.path()).await;
        let status = subject.stop().await.expect("it exits within the limit");
        assert_eq!(
            status.code(),
            Some(0),
            "a SIGCONT woke the subject's process"
        );
    }

    /// A scenario that fails between its freeze and its thaw leaves the subject frozen: the stop
    /// wakes it, or SIGTERM would wait on it for good.
    #[tokio::test]
    async fn stop_wakes_a_subject_the_kit_froze() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"
            trap 'exit 0' TERM
            : >"$1/ready"
            while :; do sleep 0.05; done
        "#;
        let mut subject = started(script, dir.path()).await;
        subject.freeze();
        let status = subject.stop().await.expect("it exits within the limit");
        assert_eq!(status.code(), Some(0));
    }
}
