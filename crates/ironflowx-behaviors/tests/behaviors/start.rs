//! The thread that starts every process of the runner, `starter`, but the copy of a data directory
//! (README). On macOS std makes a pipe and only then sets close-on-exec on its two ends, so a child
//! that another thread starts in between holds them, and a reader of the pipe gets no end-of-file
//! until that child has exited too (#53). The runner makes a pipe only in a start, for the build's
//! stdout and a command's stdin, so no child starts while one is made. A step that awaits its start
//! holds the thread that runs the scenarios only to ask for it. One that does not await, as each
//! of `cli.feature` does, holds it for the start too, as it does for the command.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::thread::{self, ThreadId};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{WaitId, WaitIdOptions, waitid};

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
pub fn spawn(command: &mut Command) -> std::io::Result<Child> {
    assert!(on_starter(), "a process starts on the starter thread (#53)");
    command.spawn()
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
}
