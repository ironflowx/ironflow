//! The kit's clock: the host clock plus an offset the kit only ever moves forward.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::Duration;

use ironflowx_core::{Clock, Timestamp};
use ironflowx_operations::HostClock;

/// It runs in real time, so heartbeats and leases keep their real lengths, and a jump takes the
/// engine past a deadline at once. Its copies share the offset.
#[derive(Clone, Default)]
pub struct OffsetClock(Arc<AtomicI64>);

impl OffsetClock {
    /// Moves the clock forward by `by`, for every copy.
    pub fn advance(&self, by: Duration) {
        let millis = i64::try_from(by.as_millis()).unwrap_or(i64::MAX);
        // Saturating, so no jump takes the offset back.
        let _ = self
            .0
            .try_update(Relaxed, Relaxed, |at| Some(at.saturating_add(millis)));
    }
}

impl Clock for OffsetClock {
    fn now(&self) -> Timestamp {
        let host = HostClock.now().as_millis();
        Timestamp::from_millis(host.saturating_add(self.0.load(Relaxed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jump_moves_every_copy_forward_by_its_length() {
        let clock = OffsetClock::default();
        let engines = clock.clone();
        let before = engines.now().as_millis();
        clock.advance(Duration::from_secs(3_600));
        let moved = engines.now().as_millis() - before;
        // The host clock ran on between the two readings, by far less than a minute.
        assert!((3_600_000..3_660_000).contains(&moved), "{moved}");
    }

    #[test]
    fn a_jump_past_the_end_of_time_stops_there() {
        let clock = OffsetClock::default();
        clock.advance(Duration::MAX);
        clock.advance(Duration::MAX);
        assert_eq!(clock.now().as_millis(), i64::MAX);
    }
}
