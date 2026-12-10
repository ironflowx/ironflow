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

use std::borrow::BorrowMut;
use std::io::{self, PipeReader, PipeWriter};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};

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
