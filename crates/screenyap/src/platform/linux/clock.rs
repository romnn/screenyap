//! The clock of pointer events and drawings.

use crate::clock::MonotonicTime;

/// Now on `CLOCK_MONOTONIC`, the clock the capture pipeline runs on.
pub fn monotonic_now() -> MonotonicTime {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let nanos = u64::try_from(now.tv_nsec).unwrap_or(0);
    MonotonicTime::from_nanos(seconds.saturating_mul(1_000_000_000).saturating_add(nanos))
}
