//! The thread that starts every process of the runner, `starter`, but the copy of a data directory
//! (README), and the start itself. On macOS std makes a pipe or a socket and only then sets
//! close-on-exec on it, so a child that another thread starts in between holds it: a reader of the
//! pipe gets no end-of-file, and the peer of the socket no end of the connection, until that child
//! has exited too (#53). A start here gives the child no file of the runner's but its stdin, stdout
//! and stderr, so no file another thread makes can be held by one. The build is the one start that
//! std makes, for its piped stdout, and no child starts while that pipe is made. A step that awaits
//! its start holds the thread that runs the scenarios only to ask for it. One that does not await,
//! as each of `cli.feature` does, holds it for the start too, as it does for the command.

use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd as _, AsRawFd as _, RawFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::process::{CommandEnvs, ExitStatus};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::thread::{self, ThreadId};
use std::time::Duration;

use libc::{c_char, c_int};
use rustix::io::{Errno, FdFlags, fcntl_dupfd_cloexec, fcntl_setfd};
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, WaitOptions, kill_process, waitid, waitpid,
};

type Job = Box<dyn FnOnce() + Send>;

/// The thread, and the queue of what it is to run.
struct Starter {
    jobs: Sender<Job>,
    thread: ThreadId,
}

static STARTER: OnceLock<Starter> = OnceLock::new();

fn starter() -> &'static Starter {
    STARTER.get_or_init(|| {
        let (jobs, queued) = mpsc::channel::<Job>();
        let thread = thread::Builder::new()
            .name("starter".into())
            .spawn(move || queued.into_iter().for_each(|job| job()))
            .expect("the starter thread starts");
        let thread = thread.thread().id();
        Starter { jobs, thread }
    })
}

fn on_starter() -> bool {
    thread::current().id() == starter().thread
}

/// Starts `command`. It must run on the starter thread, as each start of the runner does.
pub fn spawn(command: &mut Command) -> io::Result<Process> {
    assert!(on_starter(), "a process starts on the starter thread (#53)");
    command.start()
}

/// What a child reads as its stdin, or writes as its stdout or stderr.
pub enum Io {
    /// `/dev/null`.
    Null,
    /// The runner's own.
    Inherit,
    File(File),
}

impl From<File> for Io {
    fn from(file: File) -> Self {
        Self::File(file)
    }
}

/// A process for `spawn` to start. std's `Command` keeps its program, arguments, variables and
/// directory, and gives them back. It gives back neither the stdio nor the process group, so these
/// are kept here. Only what `spawn` reads can be set, so no setting is lost.
pub struct Command {
    std: std::process::Command,
    stdio: [Io; 3],
    /// The process group to start in: 0 for one of its own, whose ID is the child's.
    group: Option<libc::pid_t>,
}

impl Command {
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            std: std::process::Command::new(program),
            stdio: [Io::Inherit, Io::Inherit, Io::Inherit],
            group: None,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.std.arg(arg);
        self
    }

    pub fn args(&mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> &mut Self {
        self.std.args(args);
        self
    }

    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.std.env(name, value);
        self
    }

    pub fn envs<K, V>(&mut self, variables: impl IntoIterator<Item = (K, V)>) -> &mut Self
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.std.envs(variables);
        self
    }

    pub fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.std.env_remove(name);
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.std.current_dir(dir);
        self
    }

    pub fn stdin(&mut self, io: impl Into<Io>) -> &mut Self {
        self.stdio[0] = io.into();
        self
    }

    pub fn stdout(&mut self, io: impl Into<Io>) -> &mut Self {
        self.stdio[1] = io.into();
        self
    }

    pub fn stderr(&mut self, io: impl Into<Io>) -> &mut Self {
        self.stdio[2] = io.into();
        self
    }

    /// In a process group of its own, whose ID is the child's.
    pub fn own_group(&mut self) -> &mut Self {
        self.group = Some(0);
        self
    }

    /// In the process group that `leader` leads, which must be in this process's session.
    pub fn join_group(&mut self, leader: Pid) -> &mut Self {
        self.group = Some(leader.as_raw_nonzero().get());
        self
    }

    pub fn get_program(&self) -> &OsStr {
        self.std.get_program()
    }

    pub fn get_envs(&self) -> CommandEnvs<'_> {
        self.std.get_envs()
    }

    /// Starts it with `posix_spawn`, which closes in the child each file of the runner's but its
    /// stdin, stdout and stderr: `POSIX_SPAWN_CLOEXEC_DEFAULT` on macOS, and
    /// `posix_spawn_file_actions_addclosefrom_np` on Linux. SIGPIPE is set to its default, as std
    /// sets it.
    fn start(&self) -> io::Result<Process> {
        let variables = self.variables();
        let programs = self
            .programs(&variables)?
            .into_iter()
            .map(|program| c_string(program.into_os_string()))
            .collect::<io::Result<Vec<_>>>()?;
        let argv = Strings::new(
            [self.std.get_program()]
                .into_iter()
                .chain(self.std.get_args()),
        )?;
        let envp = Strings::new(variables.into_iter().map(|(mut variable, value)| {
            variable.push("=");
            variable.push(value);
            variable
        }))?;
        let null = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")?;
        let mut actions = Actions::new()?;
        for (fd, io) in (0..).zip(&self.stdio) {
            match io {
                Io::Null => actions.dup2(null.as_raw_fd(), fd)?,
                Io::File(file) => actions.dup2(file.as_raw_fd(), fd)?,
                Io::Inherit => actions.inherit(fd)?,
            }
        }
        let dir = self.std.get_current_dir();
        let dir = dir
            .map(|dir| c_string(dir.as_os_str().to_owned()))
            .transpose()?;
        if let Some(dir) = &dir {
            actions.chdir(dir)?;
        }
        actions.close_the_rest()?;
        let mut attributes = Attributes::new(self.group)?;
        // As `execvp` on macOS and glibc: the next path after one that is not there or cannot be
        // reached, and after one that is not this process's to run, with EACCES at the end if one
        // was not. Unlike `execvp`, a file that is not an executable (ENOEXEC) is not given to
        // `sh`: the start fails.
        let mut error = Errno::NOENT;
        for program in &programs {
            let mut pid = 0;
            // SAFETY: each pointer is to a value that lives until the call returns, and `argv`
            // and `envp` each end with a null pointer.
            let started = unsafe {
                libc::posix_spawn(
                    &mut pid,
                    program.as_ptr(),
                    actions.get(),
                    attributes.get(),
                    argv.pointers.as_ptr(),
                    envp.pointers.as_ptr(),
                )
            };
            if started == 0 {
                let pid = Pid::from_raw(pid).expect("a child's ID is positive");
                return Ok(Process { pid, status: None });
            }
            match Errno::from_raw_os_error(started) {
                Errno::ACCESS => error = Errno::ACCESS,
                Errno::NOENT
                | Errno::NOTDIR
                | Errno::LOOP
                | Errno::NAMETOOLONG
                | Errno::STALE
                | Errno::NODEV
                | Errno::TIMEDOUT => {}
                other => return Err(other.into()),
            }
        }
        Err(error.into())
    }

    /// The variables the child gets: the runner's, as this command changes them.
    fn variables(&self) -> BTreeMap<OsString, OsString> {
        let mut variables: BTreeMap<_, _> = std::env::vars_os().collect();
        for (name, value) in self.std.get_envs() {
            match value {
                Some(value) => variables.insert(name.to_owned(), value.to_owned()),
                None => variables.remove(name),
            };
        }
        variables
    }

    /// The absolute paths the program may have, in the order to try them. A name with no `/` is
    /// looked up in the child's PATH, as `execvp` looks it up; `posix_spawnp` would look in the
    /// runner's. A relative path is taken from the child's directory.
    fn programs(&self, variables: &BTreeMap<OsString, OsString>) -> io::Result<Vec<PathBuf>> {
        let program = self.std.get_program();
        let dir =
            std::env::current_dir()?.join(self.std.get_current_dir().unwrap_or(Path::new("")));
        if program.as_bytes().contains(&b'/') {
            return Ok(vec![dir.join(program)]);
        }
        let path = variables
            .get(OsStr::new("PATH"))
            .map_or(OsStr::new("/usr/bin:/bin"), OsString::as_os_str);
        let programs = std::env::split_paths(path).map(|entry| dir.join(entry).join(program));
        Ok(programs.collect())
    }
}

/// `text` as `posix_spawn` takes it.
fn c_string(text: OsString) -> io::Result<CString> {
    CString::new(text.into_vec()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// The list of strings that `posix_spawn` takes: a pointer to each, then a null pointer.
struct Strings {
    _strings: Vec<CString>,
    pointers: Vec<*mut c_char>,
}

impl Strings {
    fn new(texts: impl IntoIterator<Item = impl AsRef<OsStr>>) -> io::Result<Self> {
        let strings = texts
            .into_iter()
            .map(|text| c_string(text.as_ref().to_owned()))
            .collect::<io::Result<Vec<_>>>()?;
        // Each points into its string's own allocation, which a move of the vector keeps.
        let pointers = strings
            .iter()
            .map(|string| string.as_ptr().cast_mut())
            .chain([std::ptr::null_mut()])
            .collect();
        Ok(Self {
            _strings: strings,
            pointers,
        })
    }
}

/// A `posix_spawn` function's result, which is an error number.
fn check(result: c_int) -> io::Result<()> {
    match result {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("the runner starts processes on macOS and Linux only");

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// From `<spawn.h>`: keeps `fd` open in a child that `POSIX_SPAWN_CLOEXEC_DEFAULT` starts. The
    /// libc crate does not declare it.
    fn posix_spawn_file_actions_addinherit_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        fd: c_int,
    ) -> c_int;
}

/// What the child does, in order, before its program runs.
struct Actions(Box<MaybeUninit<libc::posix_spawn_file_actions_t>>);

impl Actions {
    fn new() -> io::Result<Self> {
        let mut actions = Box::new(MaybeUninit::uninit());
        // SAFETY: it sets the value, which the drop destroys. `Self` is made only once it is set.
        check(unsafe { libc::posix_spawn_file_actions_init(actions.as_mut_ptr()) })?;
        Ok(Self(actions))
    }

    fn get(&mut self) -> *mut libc::posix_spawn_file_actions_t {
        self.0.as_mut_ptr()
    }

    /// `from`, a file of the runner's that is not its stdio, as the child's `to`.
    fn dup2(&mut self, from: RawFd, to: c_int) -> io::Result<()> {
        if from <= 2 {
            let message = format!("file {from} is the runner's stdio, not a file for {to}");
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        // SAFETY: the actions are set (`new`).
        check(unsafe { libc::posix_spawn_file_actions_adddup2(self.get(), from, to) })
    }

    /// The runner's `fd`, one of its stdio, as the child's.
    #[cfg(target_os = "macos")]
    fn inherit(&mut self, fd: c_int) -> io::Result<()> {
        // SAFETY: the actions are set (`new`).
        check(unsafe { posix_spawn_file_actions_addinherit_np(self.get(), fd) })
    }

    /// The runner's `fd`, one of its stdio, as the child's: `close_the_rest` closes only from 3 up.
    #[cfg(target_os = "linux")]
    fn inherit(&mut self, _fd: c_int) -> io::Result<()> {
        Ok(())
    }

    fn chdir(&mut self, dir: &CString) -> io::Result<()> {
        // SAFETY: the actions are set (`new`), and `dir` lives until the start, though Darwin and
        // glibc each keep a copy.
        check(unsafe { libc::posix_spawn_file_actions_addchdir_np(self.get(), dir.as_ptr()) })
    }

    /// Closes in the child each file from 3 up, once its stdio is set.
    #[cfg(target_os = "linux")]
    fn close_the_rest(&mut self) -> io::Result<()> {
        // SAFETY: the actions are set (`new`).
        check(unsafe { libc::posix_spawn_file_actions_addclosefrom_np(self.get(), 3) })
    }

    /// `POSIX_SPAWN_CLOEXEC_DEFAULT` (`Attributes`) closes each file these do not name.
    #[cfg(target_os = "macos")]
    fn close_the_rest(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Actions {
    fn drop(&mut self) {
        // SAFETY: the actions are set (`new`), and nothing uses them after this.
        unsafe { libc::posix_spawn_file_actions_destroy(self.get()) };
    }
}

/// How the child starts: SIGPIPE at its default, in `group` if one is given, and on macOS with each
/// file closed that `Actions` does not name.
struct Attributes(Box<MaybeUninit<libc::posix_spawnattr_t>>);

impl Attributes {
    fn new(group: Option<libc::pid_t>) -> io::Result<Self> {
        let mut attributes = Box::new(MaybeUninit::uninit());
        // SAFETY: it sets the value, which the drop destroys. `Self` is made only once it is set.
        check(unsafe { libc::posix_spawnattr_init(attributes.as_mut_ptr()) })?;
        let mut this = Self(attributes);
        let mut flags = libc::POSIX_SPAWN_SETSIGDEF;
        #[cfg(target_os = "macos")]
        {
            flags |= libc::POSIX_SPAWN_CLOEXEC_DEFAULT;
        }
        let mut signals = MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: `sigemptyset` sets the set that `sigaddset` and the attributes then read.
        unsafe {
            libc::sigemptyset(signals.as_mut_ptr());
            libc::sigaddset(signals.as_mut_ptr(), libc::SIGPIPE);
            check(libc::posix_spawnattr_setsigdefault(
                this.get(),
                signals.as_ptr(),
            ))?;
        }
        if let Some(group) = group {
            flags |= libc::POSIX_SPAWN_SETPGROUP;
            // SAFETY: the attributes are set.
            check(unsafe { libc::posix_spawnattr_setpgroup(this.get(), group) })?;
        }
        let flags = flags.try_into().expect("the flags fit a short");
        // SAFETY: the attributes are set.
        check(unsafe { libc::posix_spawnattr_setflags(this.get(), flags) })?;
        Ok(this)
    }

    fn get(&mut self) -> *mut libc::posix_spawnattr_t {
        self.0.as_mut_ptr()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the attributes are set (`new`), and nothing uses them after this.
        unsafe { libc::posix_spawnattr_destroy(self.get()) };
    }
}

/// How long the drop of a `Process` waits for it to end after SIGKILL.
pub const REAP: Duration = Duration::from_secs(10);

/// A process `spawn` started, which is the runner's to reap, as std's `Child` is. Unlike a
/// `Child`, it is a guard: the drop of one not reaped sends it SIGKILL and reaps it within `REAP`,
/// and writes a kill that fails, or a process that does not end, to stderr, with no panic: a panic
/// in a drop while a panic unwinds would abort the runner.
pub struct Process {
    pid: Pid,
    /// Its exit status, once reaped: its ID may then be another process's.
    status: Option<ExitStatus>,
}

impl Process {
    pub fn pid(&self) -> Pid {
        self.pid
    }

    /// Its exit status if it has exited, which reaps it, as `Child::try_wait`.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            let waited = waitpid(Some(self.pid), WaitOptions::NOHANG)?;
            self.status = waited.map(|(_, status)| ExitStatus::from_raw(status.as_raw()));
        }
        Ok(self.status)
    }

    /// Waits for it to exit, and reaps it, as `Child::wait`.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.status {
                return Ok(status);
            }
            match waitpid(Some(self.pid), WaitOptions::empty()) {
                Ok(waited) => {
                    self.status = waited.map(|(_, status)| ExitStatus::from_raw(status.as_raw()));
                }
                Err(Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Sends it SIGKILL, as `Child::kill`: none once it is reaped.
    pub fn kill(&mut self) -> io::Result<()> {
        if self.status.is_none() {
            kill_process(self.pid, Signal::KILL)?;
        }
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Not reaped, so the ID is still its own.
        if self.status.is_none() {
            let pid = self.pid.as_raw_nonzero();
            // ESRCH: it has ended, and is reaped below.
            match kill_process(self.pid, Signal::KILL) {
                Ok(()) | Err(Errno::SRCH) => {}
                Err(e) => {
                    let _ = writeln!(io::stderr(), "the kill of process {pid}: {e}");
                }
            }
            let reaped = super::wait::poll(REAP, || self.try_wait().transpose());
            if !matches!(reaped, Some(Ok(_))) {
                let line =
                    format!("process {pid} did not end in {REAP:?} after SIGKILL: {reaped:?}");
                let _ = writeln!(io::stderr(), "{line}");
            }
        }
    }
}

/// Queues `f`, which starts processes, for the starter thread, which gives `answer` what it
/// returned or how it panicked. The thread runs each in turn, and lives as long as the process.
fn queue<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    answer: impl FnOnce(thread::Result<T>) + Send + 'static,
) {
    let job = move || answer(catch_unwind(AssertUnwindSafe(f)));
    starter()
        .jobs
        .send(Box::new(job))
        .expect("the starter thread runs");
}

/// What `f` returns, run on the starter thread and awaited, so a step that awaits it holds no other
/// scenario meanwhile. A panic of `f` is the caller's.
pub async fn started<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (answer, answered) = tokio::sync::oneshot::channel();
    queue(f, move |result| drop(answer.send(result)));
    let result = answered.await.expect("the starter thread answers");
    result.unwrap_or_else(|panic| resume_unwind(panic))
}

/// As `started`, for a caller that holds its thread until then: a step that does not await, or a
/// thread of its own.
pub fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    assert!(
        !on_starter(),
        "the starter thread waits for no start of its own"
    );
    let (answer, answered) = mpsc::sync_channel(1);
    queue(f, move |result| drop(answer.send(result)));
    let result = answered.recv().expect("the starter thread answers");
    result.unwrap_or_else(|panic| resume_unwind(panic))
}

/// The starter on work made for it: a start awaited yields, a start from another thread fails and
/// starts nothing, and a panic on the starter thread is its caller's and leaves the thread to run
/// the next. It runs before anything else starts a process.
pub async fn fixtures() {
    let here = thread::current().id();
    let ran = started(|| thread::current().id()).await;
    assert_ne!(ran, here, "f on the starter thread");
    assert_eq!(blocking(|| thread::current().id()), ran, "one thread");

    // While f runs, the future that awaits it yields: the one joined with it can release f. The
    // release comes after a timer, so a future that holds its thread for f holds it by then, and f
    // gives up after 5 seconds.
    let (release, released) = mpsc::channel::<()>();
    let waits = started(move || released.recv_timeout(Duration::from_secs(5)).is_ok());
    let releases = async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        // f is gone if it gave up: the assert below then names the fault.
        let _ = release.send(());
    };
    let (was_released, ()) = tokio::join!(biased; waits, releases);
    assert!(was_released, "a start awaited yields while it runs");

    // Planted panics, kept out of the log. No other thread runs a step yet.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let elsewhere = catch_unwind(|| spawn(&mut Command::new("true")));
    let panicked = catch_unwind(|| blocking(|| panic!("planted")));
    std::panic::set_hook(hook);
    assert!(elsewhere.is_err(), "a start off the starter thread");
    // ECHILD: this process has no child, ended or not, so `true` did not start.
    let child = waitid(WaitId::All, WaitIdOptions::EXITED | WaitIdOptions::NOWAIT);
    assert_eq!(child.err(), Some(Errno::CHILD), "nothing started off it");
    let message = panicked.expect_err("the caller's panic");
    assert_eq!(message.downcast_ref::<&str>(), Some(&"planted"));
    assert_eq!(started(|| 7).await, 7, "the starter runs on");
    bare_child();
}

/// A child holds its stdin, stdout and stderr, and no other file of the runner's: here a pipe and a
/// socket that are not close-on-exec, as one that another thread makes on macOS is until that
/// thread sets the flag (#53). Each is planted from file 100 up: the child's loader may have a file
/// of its own open, from 3 up, when the list is read.
fn bare_child() {
    let (reader, writer) = io::pipe().unwrap();
    let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let planted: Vec<_> = [reader.as_fd(), writer.as_fd(), socket.as_fd()]
        .into_iter()
        .map(|file| {
            let planted = fcntl_dupfd_cloexec(file, 100).unwrap();
            fcntl_setfd(&planted, FdFlags::empty()).unwrap();
            planted
        })
        .collect();
    let numbers: Vec<RawFd> = planted.iter().map(|file| file.as_raw_fd()).collect();
    let mut sleep = Command::new("sleep");
    sleep
        .arg("600")
        .stdin(Io::Null)
        .stdout(Io::Null)
        .stderr(Io::Null);
    // A guard: its drop kills and reaps it, however this ends.
    let child = blocking(move || spawn(&mut sleep).unwrap());
    let held = files(child.pid());
    drop(child);
    assert!(
        held.starts_with(&[0, 1, 2]) && !held.iter().any(|file| numbers.contains(file)),
        "the files a child holds: {held:?}, with {numbers:?} planted"
    );
}

/// The files that the process `pid` holds, by number.
#[cfg(target_os = "macos")]
fn files(pid: Pid) -> Vec<RawFd> {
    let mut capacity = 64;
    loop {
        let mut held = Vec::<libc::proc_fdinfo>::with_capacity(capacity);
        let room = held.capacity() * size_of::<libc::proc_fdinfo>();
        // SAFETY: the call writes at most `room` bytes into the vector's spare room.
        let bytes = unsafe {
            let buffer = held.as_mut_ptr().cast();
            libc::proc_pidinfo(
                pid.as_raw_nonzero().get(),
                libc::PROC_PIDLISTFDS,
                0,
                buffer,
                c_int::try_from(room).unwrap(),
            )
        };
        let bytes = usize::try_from(bytes).expect("the files of a child");
        // A full buffer may hold only the first of them: the list is cut to fit it.
        if bytes >= room {
            capacity *= 2;
            continue;
        }
        // SAFETY: the call set this many whole entries.
        unsafe { held.set_len(bytes / size_of::<libc::proc_fdinfo>()) };
        let mut held: Vec<RawFd> = held.iter().map(|file| file.proc_fd).collect();
        held.sort_unstable();
        return held;
    }
}

/// The files that the process `pid` holds, by number.
#[cfg(target_os = "linux")]
fn files(pid: Pid) -> Vec<RawFd> {
    let dir = std::fs::read_dir(format!("/proc/{}/fd", pid.as_raw_nonzero())).unwrap();
    let mut held: Vec<RawFd> = dir
        .map(|file| file.unwrap().file_name().to_str().unwrap().parse().unwrap())
        .collect();
    held.sort_unstable();
    held
}
