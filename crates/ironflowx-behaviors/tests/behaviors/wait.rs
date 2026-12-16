//! Waits with an end, none left to what it waits for (#53), and `apart`, whose end is that of the
//! wait it is given.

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
/// own. The copy in `Audit::directory` has none, on any thread (README).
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
