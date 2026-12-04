//! Instants on the platform's monotonic clock, which overlay events and captured frames share.

/// An instant on the platform's monotonic clock, in nanoseconds since an arbitrary origin.
///
/// On Linux this is `CLOCK_MONOTONIC`, which GStreamer's system clock and the overlay use.
/// On macOS it is the host time clock that ScreenCaptureKit stamps its frames with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MonotonicTime {
    nanos: u64,
}

impl MonotonicTime {
    /// The instant `nanos` nanoseconds after the clock's origin.
    #[must_use]
    pub fn from_nanos(nanos: u64) -> Self {
        Self { nanos }
    }

    /// Nanoseconds since the clock's origin.
    #[must_use]
    pub fn as_nanos(self) -> u64 {
        self.nanos
    }
}
