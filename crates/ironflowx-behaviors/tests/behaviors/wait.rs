//! Waits with an end, none left to what it waits for (#53), and `apart`, whose end is that of the
//! wait it is given.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::task::Poll;
use std::time::{Duration, Instant};

/// What `f` gives, asked every 10 milliseconds until it gives it, or `None` once `bound` has
/// passed. It holds its thread between the asks.
pub fn poll<T>(bound: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let started = Instant::now();
    loop {
        if let Some(value) = f() {
            return Some(value);
        }
        if started.elapsed() >= bound {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What `f` returns, run on a thread of its own, if it ends within `bound`. Not a blocking task of
/// the runtime, which waits for each of those when it shuts down: a thread left behind here ends
/// with the process.
pub async fn within<T: Send + 'static>(
    bound: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let thread = std::thread::spawn(f);
    let started = Instant::now();
    while !thread.is_finished() {
        if started.elapsed() >= bound {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Some(
        thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
    )
}

/// What `f` returns, run on a thread of its own, for work that owns no process, as the read of a
/// file. It fails as `what` unless that thread gives what `f` returns within `bound` (`in_time`). A
/// thread left at the bound ends with the process. foundation#434's `Aside` waits the same way.
pub async fn aside<T: Send + 'static>(
    what: &str,
    bound: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    in_time(bound, f).await.unwrap_or_else(|took| {
        let took = took.map(|took| format!(": it took {took:?}"));
        panic!("{what}: not done in {bound:?}{}", took.unwrap_or_default())
    })
}

/// What `f` returns, run on a thread of its own, if that thread gives it within `bound`; if not,
/// how long the thread took to give it, if it has. The time is read from just before the thread
/// starts to when the thread gives the value, under the lock that the awaiting side asks under
/// (`clocked`). So a value given in time counts when the awaiting side sees it late, as when its
/// thread was held, and a value given late does not when it sees it at once. A thread held after
/// `f` returns and before it gives the value counts that time too: the error is toward a fail. The
/// thread is not joined: a value counts once given, though the thread may still run. A panic of `f`
/// is the caller's, unless the awaiting side has given up: then only `f`'s thread prints it. A
/// value given late, before the awaiting side gives up, is dropped on the awaiting side's thread,
/// so `T` must be one that drops at once, as a `String`. One given after that is dropped on `f`'s
/// thread.
pub fn in_time<T: Send + 'static>(
    bound: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Result<T, Option<Duration>>> {
    let started = Instant::now();
    clocked(
        bound,
        f,
        move || started.elapsed(),
        move || started.elapsed(),
    )
}

/// What the thread of `in_time` has given.
enum Given<T> {
    /// Nothing yet.
    Not,
    /// What `f` gave, or its panic, and the time read as the thread gave it.
    Value(std::thread::Result<T>, Duration),
    /// Nothing, and nothing is taken now: the awaiting side gave up at the bound.
    Left,
}

/// `in_time` on the clocks given: `took` is read once, by `f`'s thread as it gives its value, and
/// `waited` by the awaiting side at each ask. Both are read under one lock, so the two sides agree:
/// a value not given when the awaiting side reads the bound is given, if ever, after it. The
/// awaiting side does not wait for the lock: the thread holds it only to give its value.
fn clocked<T: Send + 'static>(
    bound: Duration,
    f: impl FnOnce() -> T + Send + 'static,
    took: impl FnOnce() -> Duration + Send + 'static,
    waited: impl Fn() -> Duration,
) -> impl Future<Output = Result<T, Option<Duration>>> {
    let slot = Arc::new(Mutex::new(Given::Not));
    let giving = Arc::clone(&slot);
    std::thread::spawn(move || {
        let value = std::panic::catch_unwind(AssertUnwindSafe(f));
        let mut given = giving.lock().unwrap_or_else(PoisonError::into_inner);
        if let Given::Not = *given {
            *given = Given::Value(value, took());
        }
    });
    async move {
        loop {
            let given = match slot.try_lock() {
                Ok(given) => Some(given),
                Err(TryLockError::Poisoned(given)) => Some(given.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            };
            if let Some(mut given) = given {
                let waited = waited();
                match std::mem::replace(&mut *given, Given::Left) {
                    Given::Value(value, took) => {
                        drop(given);
                        let value = value.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                        return if took < bound {
                            Ok(value)
                        } else {
                            Err(Some(took))
                        };
                    }
                    Given::Not if waited >= bound => return Err(None),
                    Given::Not => *given = Given::Not,
                    Given::Left => unreachable!("only the awaiting side leaves its value"),
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// What `thread` returns, waited for without holding the thread that awaits it. A panic of it is
/// the caller's.
pub async fn joined<T>(thread: std::thread::JoinHandle<T>) -> T {
    while !thread.is_finished() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// What `f` returns, run on a thread of its own: for a wait that would otherwise hold the thread
/// that runs the scenarios (`timed`). Unlike `within`, it has no bound: a thread that outlived one
/// could own a started engine that nothing would then stop. So each wait given to it must have its
/// own. The copy in `Audit::directory` has `leak::files`' 60 seconds (README).
pub async fn apart<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    joined(std::thread::spawn(f)).await
}

/// What `f` gives, how long it took, and the longest its task went without being run meanwhile. The
/// scenarios share one thread, so one that holds it holds the calls of the others too, and an
/// engine closes a connection that sends it nothing for long enough (#11, #89).
pub async fn timed<T>(f: impl Future<Output = T>) -> (T, Duration, Duration) {
    let mut f = std::pin::pin!(f);
    let started = Instant::now();
    let (mut ran, mut held) = (started, Duration::ZERO);
    loop {
        let value = tokio::select! {
            biased;
            value = &mut f => Some(value),
            () = tokio::time::sleep(Duration::from_millis(50)) => None,
        };
        held = held.max(ran.elapsed());
        ran = Instant::now();
        if let Some(value) = value {
            return (value, started.elapsed(), held);
        }
    }
}

/// Each wait on work made for it: some that ends, and some that would not.
pub async fn fixtures() {
    let mut asked = 0;
    let third = poll(Duration::from_secs(60), || {
        asked += 1;
        (asked == 3).then_some(asked)
    });
    assert_eq!(third, Some(3));
    let never = poll(Duration::from_millis(50), || None::<()>);
    assert_eq!(never, None, "a poll that outlasts its bound");

    assert_eq!(within(Duration::from_secs(60), || 7).await, Some(7));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let stuck = within(Duration::from_millis(50), move || held.recv().is_ok());
    assert_eq!(stuck.await, None, "work that outlasts its bound");
    drop(release);

    assert_eq!(in_time(Duration::from_secs(60), || 7).await, Ok(7));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let stuck = in_time(Duration::from_millis(50), move || held.recv().is_ok());
    assert_eq!(stuck.await, Err(None), "work not done at the bound");
    drop(release);
    // Each order of the two reads of the clock, the thread's and the awaiting side's, on clocks
    // set here: no order is left to the scheduler.
    let bound = Duration::from_millis(50);
    let early = clocked(bound, || 7, || Duration::ZERO, || Duration::ZERO);
    assert_eq!(early.await, Ok(7), "work done in time, seen in time");
    let late = clocked(bound, || 7, move || bound, || Duration::ZERO);
    assert_eq!(late.await, Err(Some(bound)), "work done late");
    // Both clocks just before the bound: one ask before the thread gives its value, and one after.
    let just = bound - Duration::from_nanos(1);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let f = move || {
        held.recv().unwrap();
        7
    };
    let mut before = std::pin::pin!(clocked(bound, f, move || just, move || just));
    let asked = std::future::poll_fn(|cx| Poll::Ready(before.as_mut().poll(cx))).await;
    assert!(
        asked.is_pending(),
        "work not yet done, just before the bound"
    );
    release.send(()).unwrap();
    assert_eq!(before.await, Ok(7), "work done just before the bound");
    let (release, held) = std::sync::mpsc::channel::<()>();
    let left = clocked(
        bound,
        move || held.recv().is_ok(),
        move || bound,
        move || bound,
    );
    assert_eq!(
        left.await,
        Err(None),
        "work not done at the bound, done after it"
    );
    drop(release);
    // The thread reads its time and stops there, the lock held, until the awaiting side has asked
    // once, past the bound: that ask must neither give up on a value given in time nor wait for
    // the lock. An ask that waits for it is held until the thread goes on, after 60 seconds, and
    // then fails here: these fixtures run before any watchdog.
    let backstop = Duration::from_secs(60);
    let (timing, timings) = std::sync::mpsc::channel::<()>();
    let (go, gone) = std::sync::mpsc::channel::<()>();
    let took = move || {
        timing.send(()).unwrap();
        let _ = gone.recv_timeout(backstop);
        Duration::ZERO
    };
    let mut seen_late = std::pin::pin!(clocked(bound, || 7, took, move || bound));
    timings
        .recv_timeout(backstop)
        .expect("the thread reads its time");
    let asked = std::future::poll_fn(|cx| Poll::Ready(seen_late.as_mut().poll(cx))).await;
    assert!(
        asked.is_pending(),
        "an ask as the thread gives its value in time neither gives up nor waits for the lock"
    );
    let _ = go.send(());
    assert_eq!(seen_late.await, Ok(7), "work done in time, seen late");
    let panics = clocked(
        bound,
        || -> u8 { panic!("in_time's fixture: f panics, as the fixture expects") },
        || Duration::ZERO,
        || Duration::ZERO,
    );
    let panic = futures::FutureExt::catch_unwind(AssertUnwindSafe(panics)).await;
    let panic = panic.expect_err("the panic of f, the caller's");
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"in_time's fixture: f panics, as the fixture expects")
    );

    let here = std::thread::current().id();
    assert_ne!(
        apart(move || std::thread::current().id()).await,
        here,
        "f on a thread of its own"
    );
    // While f waits, the future that awaits it yields: the one joined with it can release f. The
    // release comes after a timer, so a future that yields only at first and then holds its thread
    // is held by then, and f gives up after 5 seconds.
    let (release, released) = std::sync::mpsc::channel::<()>();
    let waits = apart(move || released.recv_timeout(Duration::from_secs(5)).is_ok());
    let releases = async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        // f is gone if it gave up: the assert below then names the fault.
        let _ = release.send(());
    };
    let (was_released, ()) = tokio::join!(biased; waits, releases);
    assert!(was_released, "the wait apart yields while f waits");

    // A thread held for 300 ms during one wait, and one that runs through another.
    let hold = async { std::thread::sleep(Duration::from_millis(300)) };
    let (_, (seven, took, held)) = tokio::join!(biased; async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        hold.await;
    }, timed(async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        7
    }));
    assert_eq!(seven, 7);
    assert!(took >= Duration::from_millis(400), "{took:?}");
    assert!(
        held >= Duration::from_millis(250) && held <= took,
        "{held:?}"
    );
}
