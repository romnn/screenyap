//! The host time clock, which ScreenCaptureKit stamps its samples with and drawings share.

use objc2_core_media::{CMClock, CMTime, CMTimeFlags, CMTimeRoundingMethod};

use crate::clock::MonotonicTime;

/// Nanoseconds per second, the timescale times are converted to.
const NANOS: i32 = 1_000_000_000;

/// The current instant on the host time clock.
#[expect(
    unsafe_code,
    reason = "Core Media's clock functions are FFI calls that objc2 marks unsafe"
)]
pub fn now() -> MonotonicTime {
    // SAFETY: the host time clock exists for the life of the process, and reading it has no
    // preconditions.
    let time = unsafe { CMClock::host_time_clock().time() };
    instant(time).unwrap_or_else(|| MonotonicTime::from_nanos(0))
}

/// The instant a host-clock `time` names, or `None` when it is not a valid, finite,
/// non-negative time.
pub fn instant(time: CMTime) -> Option<MonotonicTime> {
    u64::try_from(nanos(time)?)
        .ok()
        .map(MonotonicTime::from_nanos)
}

/// `time` in nanoseconds, or `None` when it is invalid, indefinite or infinite.
#[expect(
    unsafe_code,
    reason = "converting a CMTime is an FFI call that objc2 marks unsafe"
)]
pub fn nanos(time: CMTime) -> Option<i64> {
    let finite = time.flags.contains(CMTimeFlags::Valid)
        && !time.flags.intersects(
            CMTimeFlags::Indefinite | CMTimeFlags::PositiveInfinity | CMTimeFlags::NegativeInfinity,
        );
    if !finite {
        return None;
    }
    // SAFETY: converting the timescale of a valid, finite CMTime is defined.
    let converted =
        unsafe { time.convert_scale(NANOS, CMTimeRoundingMethod::RoundHalfAwayFromZero) };
    converted
        .flags
        .contains(CMTimeFlags::Valid)
        .then_some(converted.value)
}
