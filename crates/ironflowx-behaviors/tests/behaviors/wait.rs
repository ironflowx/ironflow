//! Waits with an end: none of the runner's is left to what it waits for (#53).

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
}
