//! How these tests start a child: under a lock of the test binary's own (#72).
//!
//! On macOS std makes a pipe, a socket pair or a socket in one call and sets close-on-exec on it
//! in the next. A child that another test's thread starts in between keeps a copy, so the
//! descriptor is open until that child exits too: a reader gets no end-of-file, a pipe with no
//! reader is not broken, a closed port still connects. Under the lock no child starts in between.
//! Linux sets the flag in the same call.
//!
//! It works only if every child of the binary starts here, one that needs nothing closed too,
//! since that one could hold the copy. `clippy.toml` bans the calls that go around it, but not
//! `TcpListener::bind`: a test that needs its listener closed makes it under [`alone`].
//!
//! A socket that `accept` returns is not covered: the thread would hold the lock while it waits. A
//! test that needs such a connection closed shuts it down, which ends it whoever has a copy.
//!
//! A test starts the binary from [`binary`], not from `CARGO_BIN_EXE_ironflowx`.

use std::borrow::BorrowMut;
use std::io::{self, PipeReader, PipeWriter};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{Pid, getpid, test_kill_process};

static ALONE: Mutex<()> = Mutex::new(());

/// Runs `f` while no child starts. `f` must not call this module, and may wait only for a
/// child of its own that ends at once.
pub fn alone<T>(f: impl FnOnce() -> T) -> T {
    // A test that panicked under it has failed by itself, and left nothing half done.
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    f()
}

/// `Command::spawn`.
#[expect(clippy::disallowed_methods, reason = "under the lock")]
pub fn spawn(mut command: impl BorrowMut<Command>) -> io::Result<Child> {
    alone(|| command.borrow_mut().spawn())
}

/// `Command::output`, but for a stream `command` was given, which this replaces: stdin is empty,
/// and stdout and stderr are captured. Only the start is under the lock, not the wait.
pub fn output(mut command: impl BorrowMut<Command>) -> io::Result<Output> {
    let command = command
        .borrow_mut()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn(command)?.wait_with_output()
}

/// `std::io::pipe`.
#[expect(clippy::disallowed_methods, reason = "under the lock")]
pub fn pipe() -> io::Result<(PipeReader, PipeWriter)> {
    alone(io::pipe)
}

/// `UnixStream::pair`.
#[expect(clippy::disallowed_methods, reason = "under the lock")]
pub fn pair() -> io::Result<(UnixStream, UnixStream)> {
    alone(UnixStream::pair)
}

/// The binary, copied once for this test binary into a directory of its own under the target
/// directory's `tmp`: each test starts it from there. Cargo's file, at `CARGO_BIN_EXE_ironflowx`,
/// is not for that: on macOS each `cargo build`, a no-op too, deletes it and copies it again
/// (cargo#10196). A start from it while a build in the same target directory, such as a
/// behaviors run's, had deleted it found no file. The directory holds only the copy, named as
/// cargo names it: a subject with the directory on its `PATH` calls the CLI by that name. A test
/// that lowers this process's file size limit calls this first: the copy's writes count.
pub fn binary() -> &'static Path {
    static COPY: OnceLock<PathBuf> = OnceLock::new();
    COPY.get_or_init(|| {
        let copies = Path::new(env!("CARGO_TARGET_TMPDIR")).join("binaries");
        swept(&copies, ended);
        std::fs::create_dir_all(&copies).unwrap();
        let copy = made(&copies, std::process::id()).join("ironflowx");
        let built = Path::new(env!("CARGO_BIN_EXE_ironflowx"));
        // Under the lock: on Linux a child that started while the copy was open for writing holds
        // it so until its own exec, and a start from the copy in that time fails (ETXTBSY).
        alone(|| copied(built, &copy, Duration::from_secs(30), || {}));
        copy
    })
}

/// A new directory in `copies` for the copy of the test binary whose process ID is `id`, named
/// `<id>-<random>`. A sweep that found an ended process under `id` before this one started read
/// that one's name, and removes no other.
pub fn made(copies: &Path, id: u32) -> PathBuf {
    let dir = tempfile::Builder::new()
        .prefix(&format!("{id}-"))
        .tempdir_in(copies);
    dir.unwrap().keep()
}

/// Copies the file at `built` to `copy`. A build may have deleted that file and not yet made it
/// again: a copy that finds no file calls `missed` and asks again, for `within` at most. Cargo
/// makes the file whole in one call, by `fclonefileat` on APFS and a hard link on Linux, so there
/// a copy that opens it copies all of it. Where that call fails, cargo and std write the file in
/// parts, and a copy can open it before the last.
pub fn copied(built: &Path, copy: &Path, within: Duration, mut missed: impl FnMut()) {
    let end = Instant::now() + within;
    loop {
        match std::fs::copy(built, copy) {
            Ok(_) => return,
            Err(e) if e.kind() == io::ErrorKind::NotFound && Instant::now() < end => {
                missed();
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("the copy of {}: {e}", built.display()),
        }
    }
}

/// Removes, from `copies`, the copies of test binaries that have ended, as `ended` says of a
/// process ID. A directory there is named by its process's ID first ([`made`]): one is removed
/// when its process has ended, or when it has this process's ID, which an ended process left.
/// Each name is checked after it is read, so its process had made it and was running before.
pub fn swept(copies: &Path, mut ended: impl FnMut(Pid) -> bool) {
    let entries = match std::fs::read_dir(copies) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => panic!("{}: {e}", copies.display()),
    };
    let this = getpid();
    for entry in entries {
        let path = entry.unwrap().path();
        let id = path
            .file_name()
            .and_then(|name| name.to_str()?.split('-').next()?.parse().ok());
        let pid = id.and_then(|id: u32| Pid::from_raw(i32::try_from(id).ok()?));
        if pid.is_some_and(|pid| pid == this || ended(pid)) {
            removed(&path);
        }
    }
}

/// Whether no process has the ID `pid`: ESRCH. Another user's process answers EPERM: it runs.
pub fn ended(pid: Pid) -> bool {
    test_kill_process(pid) == Err(Errno::SRCH)
}

/// Removes `dir`, unless another test binary's sweep has removed it already.
pub fn removed(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => panic!("{}: {e}", dir.display()),
    }
}
