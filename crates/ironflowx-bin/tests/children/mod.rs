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
use std::fs::{File, TryLockError};
use std::io::{self, PipeReader, PipeWriter};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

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
/// cargo names it: a subject with the directory on its `PATH` calls the CLI by that name. This
/// process holds a lock on the directory until it ends ([`made`]), and a sweep by a test binary
/// after it removes the directory ([`swept`]). A test binary that a test runs again as its child
/// ([`again`]) makes no copy: this gives the parent's. A test that lowers this process's file size
/// limit calls this first: a copy's writes count.
pub fn binary() -> &'static Path {
    static PARENTS: OnceLock<Option<PathBuf>> = OnceLock::new();
    if let Some(copy) = PARENTS.get_or_init(|| std::env::var_os(PARENTS_COPY).map(PathBuf::from)) {
        return copy;
    }
    // With the directory, open: its lock holds while the file is open.
    static COPY: OnceLock<(PathBuf, File)> = OnceLock::new();
    &COPY
        .get_or_init(|| {
            let copies = Path::new(env!("CARGO_TARGET_TMPDIR")).join("binaries");
            swept(&copies, |_, _| {});
            std::fs::create_dir_all(&copies).unwrap();
            let (dir, held) = made(&copies, |_, _| {});
            let copy = dir.join("ironflowx");
            let built = Path::new(env!("CARGO_BIN_EXE_ironflowx"));
            // Under `alone`: on Linux a child that started while the copy was open for writing
            // holds it so until its own exec, and a start from the copy in that time fails
            // (ETXTBSY).
            alone(|| copied(built, &copy, Duration::from_secs(30), || {}));
            (copy, held)
        })
        .0
}

/// The variable that gives [`binary`] the copy of the test binary that runs this one ([`again`]).
const PARENTS_COPY: &str = "IRONFLOWX_TEST_PARENTS_COPY";

/// A command that runs the test `name` of this test binary again, as a child, under `/bin/sh` with
/// SIGXFSZ ignored: a write past a file size limit that the child lowers fails with EFBIG and does
/// not end it. The child starts the binary from this process's copy ([`binary`]), which this
/// process holds while it waits for the child. A copy of the child's own would be held only until
/// the child starts the binary in its place by `exec`, since the lock's file is close-on-exec. A
/// sweep could then remove it, and macOS ends a binary whose file is removed as it starts
/// (SIGKILL).
pub fn again(name: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "trap '' XFSZ && exec \"$@\"", name])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env(PARENTS_COPY, binary());
    command
}

/// A step of [`made`] before its lock: the window a sweep can take.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// The directory is made, and not open.
    Made,
    /// The directory is open, and not locked.
    Opened,
}

/// Makes a new directory in `copies` and locks it. It gives the directory, and the open file that
/// holds the lock until it is closed, or until this process ends. A child that starts while it is
/// open has a copy, which holds the lock until the child's exec: a test that closes it and needs
/// the lock ended closes it under [`alone`]. The lock is `flock`'s, on the directory itself. A
/// sweep removes only a directory it can lock ([`swept`]), but can find this one before the lock:
/// then this makes another, at most 100 times. `between` runs after each [`Step`], for the tests.
pub fn made(copies: &Path, mut between: impl FnMut(Step, &Path)) -> (PathBuf, File) {
    for _ in 0..100 {
        let dir = tempfile::tempdir_in(copies).unwrap().keep();
        between(Step::Made, &dir);
        // std opens it close-on-exec in the same call: no child holds the lock after this process.
        let held = match File::open(&dir) {
            Ok(held) => held,
            // A sweep has removed it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => panic!("{}: {e}", dir.display()),
        };
        between(Step::Opened, &dir);
        match held.try_lock() {
            Ok(()) => {}
            // A sweep holds it, and removes it before it lets it go.
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(e)) => panic!("the lock of {}: {e}", dir.display()),
        }
        // A sweep that held it before this lock has removed it. No sweep removes it now.
        if is_at(&held, &dir) {
            return (dir, held);
        }
    }
    panic!(
        "no directory made in {} was held after 100 tries: a sweep found each before its lock",
        copies.display()
    );
}

/// Whether `dir` names the directory `held` has open: not when a sweep has removed it, nor when
/// another directory has its name since.
fn is_at(held: &File, dir: &Path) -> bool {
    let held = held.metadata().unwrap();
    match std::fs::metadata(dir) {
        Ok(at) => (at.dev(), at.ino()) == (held.dev(), held.ino()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => panic!("{}: {e}", dir.display()),
    }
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

/// A step of [`swept`] on a directory: a window another process can take.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sweep {
    /// The directory is open, and not locked.
    Opened,
    /// The directory is removed, and its lock still held.
    Removed,
}

/// Removes, from `copies`, each directory that no process holds ([`made`]): the copies of test
/// binaries that have ended, whose locks ended with them. It holds a directory's lock until the
/// directory is removed, so a test binary that opened the directory before locks it only after,
/// and finds it gone. A process ID plays no part, so a test binary in another PID namespace on
/// the same file system, as in another container on the same volume, keeps its copy too. An
/// entry that is not a directory, such as Finder's `.DS_Store`, stays. `at` runs after each
/// [`Sweep`] step, for the tests.
pub fn swept(copies: &Path, mut at: impl FnMut(Sweep, &Path)) {
    let entries = match std::fs::read_dir(copies) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => panic!("{}: {e}", copies.display()),
    };
    for entry in entries {
        let entry = entry.unwrap();
        // Not a directory, or gone since the read: no copy to remove.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let held = match File::open(&dir) {
            Ok(held) => held,
            // Another test binary's sweep has removed it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => panic!("{}: {e}", dir.display()),
        };
        at(Sweep::Opened, &dir);
        match held.try_lock() {
            // Only while the path names the directory this has open. Another sweep can have
            // removed that one after the open, and a test binary made one under the same name.
            Ok(()) if is_at(&held, &dir) => {
                removed(&dir);
                at(Sweep::Removed, &dir);
            }
            Ok(()) => {}
            // A test binary holds it, or another sweep.
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => panic!("the lock of {}: {e}", dir.display()),
        }
        // The lock ends here, after the removal.
        drop(held);
    }
}

/// Removes `dir`, unless another test binary's sweep has removed it already.
pub fn removed(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => panic!("{}: {e}", dir.display()),
    }
}
