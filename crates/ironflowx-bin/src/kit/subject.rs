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
    #[expect(
        clippy::disallowed_methods,
        reason = "not a test's child, and the kit gives it no pipe; no unit test needs a close"
    )]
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

    /// A subject that holds a process of its own frozen, as `examples/executor.sh` holds the ones
    /// it is ending. On SIGTERM it waits for a SIGCONT that came with the signal to land, and
    /// exits 0 only if that process is frozen still: 7 if it runs, 8 if `ps` shows none. When the
    /// file `again` appears it freezes the process again, and writes `held`.
    const HOLDS_A_PROCESS: &str = r#"
        sleep 30 &
        child=$!
        state() { ps -o stat= -p "$child"; }
        # On macOS a stop that lands while the process is still becoming `sleep` is lost, so it
        # is sent until it holds.
        hold() {
            until case $(state) in T*) true ;; *) false ;; esac; do
                kill -STOP "$child"
                sleep 0.05
            done
        }
        hold
        trap 'sleep 0.3
            case $(state) in
                T*) kill -KILL "$child"; exit 0 ;;
                "") exit 8 ;;
            esac
            exit 7' TERM
        : >"$1/ready"
        while :; do
            if [ -e "$1/again" ] && [ ! -e "$1/held" ]; then
                hold
                : >"$1/held"
            fi
            sleep 0.05
        done
    "#;

    /// What a status other than exit 0 of [`HOLDS_A_PROCESS`] says.
    const NOT_HELD: &str = "exit 7: a SIGCONT woke the subject's process; 8: ps showed none";

    /// Returns once `file` is in `dir`.
    async fn written(dir: &Path, file: &str) {
        let limit = Instant::now() + Duration::from_secs(10);
        while !dir.join(file).exists() {
            assert!(Instant::now() < limit, "the subject did not write {file}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Starts `script` under `sh`, with `dir` as its `$1`, and returns once it has written
    /// `ready` there: its trap is then set.
    async fn started(script: &str, dir: &Path) -> Subject {
        let command = ["sh", "-c", script, "sh"].map(OsString::from);
        let command = [&command[..], &[dir.as_os_str().to_owned()]].concat();
        let (_, key) = generate_seed();
        let subject = Subject::start(&command, "http://127.0.0.1:1", &key, "kit@v1").unwrap();
        written(dir, "ready").await;
        subject
    }

    #[tokio::test]
    async fn stop_sends_a_subject_the_kit_did_not_freeze_sigterm_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut subject = started(HOLDS_A_PROCESS, dir.path()).await;
        let status = subject.stop().await.expect("it exits within the limit");
        assert_eq!(status.code(), Some(0), "{status}; {NOT_HELD}");
    }

    /// A subject the kit froze and woke is one it did not freeze: `lost-lease` and `step-timeout`
    /// stop theirs so.
    #[tokio::test]
    async fn stop_sends_a_subject_the_kit_has_woken_sigterm_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut subject = started(HOLDS_A_PROCESS, dir.path()).await;
        subject.freeze();
        // This wakes the subject's process too, as it wakes the whole group.
        subject.thaw();
        std::fs::write(dir.path().join("again"), "").unwrap();
        written(dir.path(), "held").await;
        let status = subject.stop().await.expect("it exits within the limit");
        assert_eq!(status.code(), Some(0), "{status}; {NOT_HELD}");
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
        assert_eq!(status.code(), Some(0), "{status}");
    }
}
