//! The `ironflowx` binary as the features start it: built once, then served as an engine whose
//! output goes to files, or run as a command that answers and exits. Each start is on the starter
//! thread (`start`), and each wait on it has an end (#53).

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ironflowx_proto::Client;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use tempfile::TempDir;

use super::output::Audit;
use super::output::leak::COPY_BOUND;
use super::start::{self, Command, Io, Process};
use super::wait::poll;
use super::watchdog::{Begun, REAP, SLEEP, Sleep, Started, Watchdog};

/// How long a wait for the binary has, and how long one `exchange` with it has.
const LATE: Duration = Duration::from_secs(30);

/// The longest a wait for `/ready` takes: `LATE` of probes, and `LATE` for the exchange of the
/// last probe.
const READY: Duration = LATE.saturating_mul(2);

/// The longest the waits of `Served::stop` take together: `READY`, `COPY_BOUND` for the copy of
/// each of its two directory audits, and `LATE` for the engine's exit.
pub const STOP: Duration = READY
    .saturating_add(COPY_BOUND.saturating_mul(2))
    .saturating_add(LATE);

/// What a loaded machine needs on top of the bounded waits that a bound adds up: the starts, which
/// have no bound of their own, the reads of the copies, and the kills.
pub const MARGIN: Duration = Duration::from_secs(60);

/// How long the fixtures of a started engine have, longer than their waits together. Each of the
/// two waits for its engine to listen (`LATE`) and to be ready (`READY`). Then `held_stderr` stops
/// its engine (`STOP`), and `gone_engine` waits for its engine to be gone (`LATE`). Each drops its
/// `Sleep`, which reaps within `REAP`. So 3 × `LATE`, 2 × `READY`, `STOP`, 2 × `REAP` and
/// `MARGIN`. A copy that hangs in the stop then fails by its own message, and kills its `cp`,
/// before the watchdog ends the run.
const FIXTURES: Duration = LATE
    .saturating_mul(3)
    .saturating_add(READY.saturating_mul(2))
    .saturating_add(STOP)
    .saturating_add(REAP.saturating_mul(2))
    .saturating_add(MARGIN);

// A `Sleep` holds the engine's stderr through the stop, until the watchdog would end the run.
const _: () = assert!(
    FIXTURES.as_secs() < SLEEP.as_secs(),
    "a Sleep outlasts the fixtures"
);

/// How long a command that answers and exits has to do both.
const ANSWER: Duration = Duration::from_secs(60);

/// How long the engine has to answer a call of a scenario step. None of them waits there.
pub const CALL: Duration = Duration::from_secs(30);

/// A client of the engine at `url`, whose every call ends within `CALL`.
pub fn client(url: &str) -> Client {
    Client::new(url).unwrap().with_timeout(CALL)
}

static BINARY: OnceLock<PathBuf> = OnceLock::new();

/// Builds the binary, as an operator would: Cargo gives a test a binary's path only within its own
/// package. Then copies it into a directory of this run's own, which the returned `TempDir` removes
/// when dropped: `main` keeps it to the run's end. Each engine, command and executor starts from
/// that copy, which no later build touches. Cargo's file is not for them: on macOS each
/// `cargo build`, a no-op too, deletes it and copies it again (cargo#10196, which copies there and
/// does not link). A start from it while another run's build had deleted it found no file.
pub fn build() -> TempDir {
    let mut cargo = std::process::Command::new(env!("CARGO"));
    // Run by cargo, this has the toolchain rustup chose in RUSTUP_TOOLCHAIN. Run alone, as
    // ci/stable.sh runs it, it has not, and rustup would choose again for each rustc by its
    // directory, which for a dependency is outside this repository: the default toolchain.
    if let Some(toolchain) = option_env!("RUSTUP_TOOLCHAIN") {
        cargo.env("RUSTUP_TOOLCHAIN", toolchain);
    }
    cargo
        .args(["build", "-p", "ironflowx-bin", "--locked"])
        .arg("--message-format=json")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // What `output` would set.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // std's start, the one whose child can hold a file of the runner's (`start`): it comes before
    // any engine runs, so no connection to one is open.
    let cargo = start::blocking(move || cargo.spawn().unwrap());
    let out = cargo.wait_with_output().unwrap();
    assert!(out.status.success(), "ironflowx-bin builds");
    let binary = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|m| m["target"]["name"] == "ironflowx" && m["target"]["kind"][0] == "bin")
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .expect("cargo names the binary");
    let dir = tempfile::Builder::new()
        .prefix("behaviors-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    // As cargo names it: an executor finds it by that name in its PATH.
    let copy = dir.path().join("ironflowx");
    let to = copy.clone();
    // On the starter thread, so that no process starts while the copy is open for writing: on Linux
    // such a child holds it so until its own exec, and a start from the copy in that time fails
    // (ETXTBSY).
    start::blocking(move || copied(&binary, &to, || {}));
    BINARY.set(copy).expect("built once");
    dir
}

/// Copies the file at `built` to `copy`. Another run's build may have deleted that file and not yet
/// copied it again: a copy that finds no file calls `missed` and asks again, for `LATE` at most.
/// Cargo makes the file whole in one call, by `fclonefileat` on APFS and a hard link on Linux, so
/// there a copy that opens it copies all of it. Where that call fails, cargo and std write the file
/// in parts, and a copy can open it before the last.
fn copied(built: &Path, copy: &Path, mut missed: impl FnMut()) {
    let done = poll(LATE, || match std::fs::copy(built, copy) {
        Ok(_) => Some(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            missed();
            None
        }
        Err(e) => panic!("the copy of {}: {e}", built.display()),
    });
    done.unwrap_or_else(|| panic!("no file at {} in {LATE:?}", built.display()));
}

fn binary() -> &'static Path {
    BINARY.get().expect("the binary is built")
}

/// `program`, with no variable of ours set.
fn unset(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("IRONFLOWX_") {
            command.env_remove(name);
        }
    }
    command
}

/// The binary, with no variable of ours set.
pub fn command() -> Command {
    unset(binary())
}

/// What `serve` is given to serve `data_dir` at `listen`.
fn serve_args(data_dir: &Path, listen: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["serve", "--log-level", "trace", "--listen", listen]
        .map(Into::into)
        .into();
    args.extend(["--data-dir".into(), data_dir.into()]);
    args
}

pub fn serve_command(data_dir: &Path, listen: &str) -> Command {
    let mut cmd = command();
    cmd.args(serve_args(data_dir, listen));
    cmd
}

/// The admin key the engine that serves `data_dir` published there.
pub fn admin_key(data_dir: &Path) -> String {
    let key = std::fs::read_to_string(data_dir.join("admin.key")).unwrap();
    key.strip_suffix('\n').expect("a newline").to_owned()
}

/// A started `ironflowx serve`, killed when dropped, and what it has logged.
pub struct Served {
    child: Process,
    stdout: File,
    log: Mutex<Log>,
}

/// What the engine has written to stderr: a file, read as it grows. Not a pipe: on macOS std
/// makes one and only then sets its ends close-on-exec, so a child another thread starts in
/// between holds them, and a reader gets no end-of-file until that child has exited too (#53).
struct Log {
    file: File,
    /// The whole lines read so far.
    lines: Vec<String>,
    /// Where in the file the next line starts.
    next: u64,
}

impl Log {
    /// Reads the lines written since the last call; at the `end`, once the engine has exited, also
    /// a last one with no newline. It reads at a place of its own: the engine writes at the file's.
    fn read(&mut self, end: bool) {
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let at = self.next + bytes.len() as u64;
            let read = self.file.read_at(&mut chunk, at).unwrap();
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        let newline = bytes.iter().rposition(|byte| *byte == b'\n');
        let whole = if end {
            bytes.len()
        } else {
            newline.map_or(0, |at| at + 1)
        };
        let text = std::str::from_utf8(&bytes[..whole]).expect("serve stderr is UTF-8");
        self.lines.extend(text.lines().map(str::to_owned));
        self.next += whole as u64;
    }

    /// The last `count` of the lines read.
    fn tail(&self, count: usize) -> String {
        self.lines[self.lines.len().saturating_sub(count)..].join("\n")
    }
}

impl Served {
    /// Scans the live engine, then stops it with SIGTERM and checks the entire output and disk.
    pub fn stop(mut self, data_dir: &Path, audit: &Audit) -> String {
        // Asked before each probe: an engine that exits between two of them is reported as gone,
        // not as a probe with no answer.
        until("ready", || {
            if let Some(gone) = self.gone(audit) {
                panic!("{gone}");
            }
            self.listens().and_then(|url| ready_at(&url).then_some(()))
        });
        audit.directory(data_dir);
        kill_process(self.child.pid(), Signal::TERM).unwrap();
        let status = until("stopped", || self.exited());
        assert_eq!(status.code(), Some(0));
        self.finished(data_dir, audit)
    }

    /// If the engine has exited with no stop of ours: how, and the end of its log, audited first.
    /// A scenario whose engine is gone fails for another reason, which would otherwise be all it
    /// says.
    fn gone(&mut self, audit: &Audit) -> Option<String> {
        let status = self.exited()?;
        let mut log = self.log.lock().unwrap();
        log.read(true);
        audit.diagnostics(log.lines.join("\n").as_bytes(), "serve stderr");
        let end = log.tail(20);
        Some(format!(
            "the engine had exited before its stop, with {status}. Its log ends:\n{end}"
        ))
    }

    /// How the engine exited, if it has: for a caller that signalled it and waits elsewhere. It is
    /// reaped by this.
    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().unwrap()
    }

    /// Checks the entire output and disk of an engine that has exited; its log.
    pub fn finished(mut self, data_dir: &Path, audit: &Audit) -> String {
        self.log.lock().unwrap().read(true);
        self.stdout.rewind().unwrap();
        let mut stdout = Vec::new();
        self.stdout.read_to_end(&mut stdout).unwrap();
        assert!(stdout.is_empty(), "TEN-3: serve stdout");
        let log = self.log();
        audit.diagnostics(log.as_bytes(), "serve stderr");
        audit.directory(data_dir);
        log
    }

    /// Searches the entire output of an engine that has ended and that no stop checks, as the
    /// engine `whose` (TEN-3): stdout must be empty, and stderr must hold no key. Stderr is read as
    /// bytes to its end, since a kill can cut its last line. The data directory is not checked
    /// here: the next engine serves it, and the stop of that engine checks it.
    ///
    /// It misses a key that a line writes with `\u` escapes when the line does not decode, as one
    /// that a kill cut: no byte holds the key, and `Audit::diagnostics` decodes only whole JSON.
    /// The engine logs through tracing's JSON layer (`main.rs`), whose serde_json escapes only
    /// quotes, backslashes and control characters, and a key holds none of them.
    pub fn searched(&self, audit: &Audit, whose: &str) {
        let stdout = whole(&self.stdout);
        assert!(stdout.is_empty(), "TEN-3: {whose} stdout");
        let stderr = whole(&self.log.lock().unwrap().file);
        audit.diagnostics(&stderr, &format!("{whose} stderr"));
    }

    /// Serves `data_dir` at `listen`, on the starter thread, as `start_command` does.
    pub fn start(data_dir: &Path, listen: &str) -> Self {
        Self::start_command(&mut serve_command(data_dir, listen))
    }

    /// Starts `command`, which serves an engine. It runs on the starter thread (`start`).
    pub fn start_command(command: &mut Command) -> Self {
        let stdout = tempfile::tempfile().unwrap();
        let stderr = tempfile::tempfile().unwrap();
        command
            .stdin(Io::Null)
            .stdout(stdout.try_clone().unwrap())
            .stderr(stderr.try_clone().unwrap());
        let child = start::spawn(command).unwrap();
        let log = Log {
            file: stderr,
            lines: Vec::new(),
            next: 0,
        };
        Self {
            child,
            stdout,
            log: Mutex::new(log),
        }
    }

    /// What `f` makes of the lines logged so far.
    fn lines<T>(&self, f: impl FnOnce(&[String]) -> T) -> T {
        let mut log = self.log.lock().unwrap();
        log.read(false);
        f(&log.lines)
    }

    pub fn log(&self) -> String {
        self.lines(|lines| lines.join("\n"))
    }

    /// The file the engine writes its stderr to, for another process to hold.
    pub fn stderr(&self) -> File {
        self.log.lock().unwrap().file.try_clone().unwrap()
    }

    /// The engine's process, for a signal or a watchdog. It is this `Served`'s to reap.
    pub fn pid(&self) -> Pid {
        self.child.pid()
    }

    /// Sends the engine SIGKILL and returns: the drop waits for its end.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }

    /// The URLs of the `listening` lines so far.
    pub fn listening(&self) -> Vec<String> {
        self.lines(|lines| lines.iter().filter_map(|line| listening(line)).collect())
    }

    /// The URL the engine listens at, once it has logged one: for a caller that waits elsewhere.
    pub fn listens(&self) -> Option<String> {
        self.listening().into_iter().next()
    }

    pub fn url(&self) -> String {
        until("listening", || self.listens())
    }

    /// Waits until `/ready` answers 200.
    pub fn ready(&self) {
        let url = self.url();
        until("ready", || (get(&url, "/ready") == 200).then_some(()));
    }
}

/// The bytes of `file` from its start, each read at a place of its own (`Log::read`).
fn whole(file: &File) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let read = file.read_at(&mut chunk, bytes.len() as u64).unwrap();
        if read == 0 {
            return bytes;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
}

/// The URL of a `listening` line of the log, if `line` is one.
fn listening(line: &str) -> Option<String> {
    let line = serde_json::from_str::<Value>(line).ok()?;
    (line["fields"]["message"] == "listening")
        .then(|| line["fields"]["url"].as_str().expect("a URL").to_owned())
}

/// What `command` writes and how it exits, as `Command::output` gives them, but through files and
/// within `ANSWER`: no pipe for another process to hold (`Log`), and no wait without an end. One
/// that outlasts it is killed, and fails the wait as `what`, which names no argument of it: one
/// may be a secret. `stdin` is what it reads, from a file too; with none, it reads nothing. It
/// starts on the starter thread, and this thread waits for it.
pub fn output(mut command: Command, stdin: Option<&[u8]>, what: &str) -> std::io::Result<Output> {
    let stdin = match stdin {
        Some(bytes) => {
            let mut file = tempfile::tempfile()?;
            file.write_all(bytes)?;
            file.rewind()?;
            Io::from(file)
        }
        None => Io::Null,
    };
    let started = start::blocking(move || answering(&mut command, stdin))?;
    started.output(what)
}

/// A command that `answering` started, which `Answering::output` waits for. One that no `output`
/// waited for, as when the thread for its wait did not start, is killed and reaped by its
/// `Process`.
pub struct Answering {
    child: Process,
    stdout: File,
    stderr: File,
}

/// What `output` does before its wait: starts `command` with `stdin`, a file or none. It runs on
/// the starter thread (`start`). For a caller that waits elsewhere.
pub fn answering(command: &mut Command, stdin: Io) -> std::io::Result<Answering> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    command
        .stdin(stdin)
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?);
    let child = start::spawn(command)?;
    Ok(Answering {
        child,
        stdout,
        stderr,
    })
}

impl Answering {
    /// The rest of `output`: the wait, within `ANSWER`, and what the command wrote.
    pub fn output(mut self, what: &str) -> std::io::Result<Output> {
        let Some(status) = poll(ANSWER, || self.child.try_wait().transpose()) else {
            let _ = self.child.kill();
            let _ = self.child.wait();
            panic!("{what} did not exit in {ANSWER:?}");
        };
        let status = status?;
        let mut out = Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        // The command wrote at the place it shares with these, which is now each one's end.
        self.stdout.rewind()?;
        self.stdout.read_to_end(&mut out.stdout)?;
        self.stderr.rewind()?;
        self.stderr.read_to_end(&mut out.stderr)?;
        Ok(out)
    }
}

/// What `f` gives, asked until it gives it. After `LATE` the wait fails as `what`.
pub fn until<T>(what: &str, f: impl FnMut() -> Option<T>) -> T {
    poll(LATE, f).unwrap_or_else(|| panic!("not {what} in time"))
}

/// A command that reads a file, a copy after a miss, and a started engine on cases made for it,
/// under a watchdog: a stop that waited for another process is failed by it, and not left to hang
/// the run. The command has a bound of its own, `ANSWER`, and the copy `LATE`, so they run before
/// the watchdog starts.
pub fn fixtures() {
    stdin_file();
    copy_after_a_miss();
    assert!(
        binary().starts_with(env!("CARGO_TARGET_TMPDIR")),
        "the binary is the run's own copy, not cargo's file"
    );
    let what = "the fixtures of a started engine";
    let watchdog = Watchdog::start(what.into(), FIXTURES);
    let scenarios = watchdog.scenarios();
    let stop = "the stop of an engine whose stderr another process holds";
    held_stderr(&scenarios.begin(stop.into()));
    gone_engine(&scenarios.begin("the report of an engine that is gone".into()));
}

/// What a command is given to read, it reads from a file: the runner makes no pipe for it, which a
/// child that another thread starts meanwhile could hold (`Log`). Perl's `-f STDIN` asks `fstat`
/// of fd 0. A shell's `[ -f /dev/stdin ]` looks the path up instead: on macOS at a load average of
/// 130 to 230, it failed for a file in 4 of 40000 starts of a probe, and `fstat` in none of 40000.
fn stdin_file() {
    let mut perl = unset("perl");
    perl.args(["-e", "exit 1 unless -f STDIN; print <STDIN>"]);
    let out = output(perl, Some(b"given"), "the read of a file").unwrap();
    assert!(out.status.success(), "stdin is a file: {out:?}");
    assert_eq!(out.stdout, b"given", "what it read");
}

/// An engine that serves `data_dir`, in a process group of its own, and a `sleep` in that group
/// that holds the engine's stderr. The group is on `fixture`'s list from its start. The `sleep` is
/// this process's child and a `Sleep`, so the group's ID stays the fixture's until the `Sleep` has
/// killed the group and taken it off the list: a stop or a drop may reap the engine meanwhile.
fn anchored(fixture: &Begun, data_dir: &Path) -> (Served, Sleep) {
    let data_dir = data_dir.to_owned();
    let (lister, ended) = (fixture.lister(), fixture.reaper());
    start::blocking(move || {
        let start = || anchor(&data_dir, "127.0.0.1:0", ended);
        lister.start(start, |(_, held)| Started::Group(held.group()))
    })
}

/// An engine that serves `data_dir` at `listen`, in a process group of its own, and a `Sleep` in
/// that group that holds the engine's stderr, for the scenario that `ended` takes the group off
/// the list of. It runs on the starter thread, in the scenario's `Lister::start`, which lists the
/// group. Until the `Sleep` is reaped, the group's ID is the scenario's, so the engine may be
/// reaped while the group is on the list.
pub fn anchor(
    data_dir: &Path,
    listen: &str,
    ended: impl Fn(Started) + Send + 'static,
) -> (Served, Sleep) {
    let mut cmd = serve_command(data_dir, listen);
    cmd.own_group();
    let served = Served::start_command(&mut cmd);
    let held = Sleep::join(served.pid(), served.stderr(), ended);
    (served, held)
}

/// A copy that finds no file asks again, until the file is there: as when another run's build has
/// deleted it and not yet copied it again. The file comes only after a miss, whole, by a rename.
fn copy_after_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    let built = dir.path().join("built");
    let copy = dir.path().join("copy");
    let (missed, misses) = std::sync::mpsc::channel();
    let (written, file) = (dir.path().join("written"), built.clone());
    let writer = std::thread::spawn(move || {
        misses.recv().expect("a miss before the copy ended");
        std::fs::write(&written, "the binary").unwrap();
        std::fs::rename(written, file).unwrap();
    });
    // The writer waits for one miss. A send after it has ended finds no receiver.
    copied(&built, &copy, || {
        let _ = missed.send(());
    });
    // A copy that ended with no miss leaves the writer no miss to wait for.
    drop(missed);
    writer.join().unwrap();
    assert_eq!(
        std::fs::read_to_string(copy).unwrap(),
        "the binary",
        "the copy of a file that came after a miss"
    );
}

/// Stops an engine whose stderr another process still holds once it has exited: a `sleep` in its
/// process group (`anchored`). A child another thread starts while std makes a pipe is such a
/// process on macOS (`Log`). The stop must not wait for it.
fn held_stderr(fixture: &Begun) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let (served, held) = anchored(fixture, &data_dir);
    served.ready();
    let mut audit = Audit::default();
    audit.file_key(&admin_key(&data_dir));
    served.stop(&data_dir, &audit);
    assert!(held.runs(), "the sleep outlives the engine");
}

/// An engine that is gone before its stop says how it went, and what it logged last.
fn gone_engine(fixture: &Begun) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let (mut served, _held) = anchored(fixture, &data_dir);
    served.ready();
    // The log's end is in the report, so it is searched for the key the engine published.
    let mut audit = Audit::default();
    audit.file_key(&admin_key(&data_dir));
    assert_eq!(served.gone(&audit), None, "a live engine");
    kill_process(served.pid(), Signal::KILL).unwrap();
    // `gone` reaps it. Its group stays on the list, and the group's ID the fixture's (`anchored`).
    let gone = until("gone", || served.gone(&audit));
    let (how, log) = gone.split_once('\n').expect("a log");
    assert_eq!(
        how,
        "the engine had exited before its stop, with signal: 9 (SIGKILL). Its log ends:"
    );
    assert!(log.lines().any(|line| listening(line).is_some()), "{log}");
}

/// What the binary at `url` answers to `request`, an HTTP/1.0 one. The exchange has `LATE` from its
/// start, its connect included: each write and each read has the time that is left. So a binary
/// that does not answer, or answers a part at a time, fails the wait instead of holding it.
fn exchange(url: &str, request: &str) -> io::Result<String> {
    let deadline = Instant::now() + LATE;
    let addr = url.strip_prefix("http://").expect("an http URL");
    let addr = addr.to_socket_addrs()?.next().expect("an address");
    let mut stream = TcpStream::connect_timeout(&addr, left(deadline)?)?;
    let mut request = request.as_bytes();
    while !request.is_empty() {
        stream.set_write_timeout(Some(left(deadline)?))?;
        match stream.write(request) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => request = &request[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let mut answer = Vec::new();
    let mut part = [0; 4096];
    loop {
        stream.set_read_timeout(Some(left(deadline)?))?;
        match stream.read(&mut part) {
            Ok(0) => break,
            Ok(n) => answer.extend_from_slice(&part[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    String::from_utf8(answer).map_err(io::Error::other)
}

/// The time before `deadline`, or a `TimedOut` error when none is left: a socket takes no timeout
/// of zero.
fn left(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the exchange's time ran out",
        ));
    }
    Ok(left)
}

/// The answer, or the failure of the wait for it, which names what was `asked` and no header of
/// it: one may hold a key.
fn answered<T>(answer: io::Result<T>, asked: &str, url: &str) -> T {
    answer.unwrap_or_else(|e| panic!("no answer to {asked} from {url} in {LATE:?}: {e}"))
}

/// The status `GET <path>` answers, with no key, if the binary answers.
fn status(url: &str, path: &str) -> io::Result<u16> {
    let answer = exchange(url, &format!("GET {path} HTTP/1.0\r\n\r\n"))?;
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok());
    status.ok_or_else(|| io::Error::other("an answer with no status"))
}

/// The status `GET <path>` answers, with no key.
pub fn get(url: &str, path: &str) -> u16 {
    answered(status(url, path), &format!("GET {path}"), url)
}

/// Whether `/ready` answers 200 at `url` by now. An engine that gives no answer is not ready: for
/// a caller that waits, and asks again.
pub fn ready_at(url: &str) -> bool {
    matches!(status(url, "/ready"), Ok(200))
}

/// What the RPC answers, as the JSON it sends.
pub fn post_json(url: &str, rpc: &str, key: &str, body: &str) -> Value {
    let length = body.len();
    let request = format!(
        "POST /{rpc} HTTP/1.0\r\nauthorization: Bearer {key}\r\n\
         content-type: application/json\r\ncontent-length: {length}\r\n\r\n{body}"
    );
    let answer = answered(exchange(url, &request), &format!("POST /{rpc}"), url);
    let (head, body) = answer.split_once("\r\n\r\n").expect("an answer");
    assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
    serde_json::from_str(body).unwrap()
}
