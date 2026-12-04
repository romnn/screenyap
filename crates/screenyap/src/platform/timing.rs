//! The capture's timeline: time zero of the file, and where a running time lands in it.
//!
//! A running time is a capture clock's time, in nanoseconds, since the capture's base time:
//! the pipeline's running time on Linux, and the host clock with a base time of zero on macOS.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::watch;

use crate::clock::MonotonicTime;
use crate::platform::FRAMES_PER_SECOND;

/// Marks a running time as not yet known.
const UNSET: u64 = u64::MAX;

/// The shared clock facts every part of the capture converts times with.
#[derive(Debug)]
pub struct Timing {
    /// Whether the screen has delivered a frame.
    video_started: AtomicBool,
    /// Time zero of the file, as a running time.
    origin: AtomicU64,
    /// The running time of the latest video frame kept.
    latest: AtomicU64,
    /// Becomes true when time zero is known.
    started: watch::Sender<bool>,
}

impl Timing {
    pub fn new() -> Self {
        Self {
            video_started: AtomicBool::new(false),
            origin: AtomicU64::new(UNSET),
            latest: AtomicU64::new(0),
            started: watch::Sender::new(false),
        }
    }

    fn origin(&self) -> Option<u64> {
        let origin = self.origin.load(Ordering::Acquire);
        (origin != UNSET).then_some(origin)
    }

    /// Whether a video frame with running time `running` belongs in the file.
    pub fn admit_video(&self, running: u64) -> bool {
        self.video_started.store(true, Ordering::Release);
        let kept = self.origin().is_some_and(|origin| running >= origin);
        if kept {
            self.latest.fetch_max(running, Ordering::AcqRel);
        }
        kept
    }

    /// Whether an audio buffer with running time `running` belongs in the file; the first one
    /// after the screen started becomes time zero.
    ///
    /// Audio buffers arrive in order on one streaming thread, so every later buffer is kept.
    pub fn admit_audio(&self, running: u64) -> bool {
        if self.origin().is_some() {
            return true;
        }
        if !self.video_started.load(Ordering::Acquire) {
            return false;
        }
        self.origin.store(running, Ordering::Release);
        self.started.send_replace(true);
        true
    }

    /// The file position of running time `running`; `None` before time zero is known and for
    /// any time before it.
    pub fn position(&self, running: u64) -> Option<Duration> {
        running
            .checked_sub(self.origin()?)
            .map(Duration::from_nanos)
    }

    /// The file position of clock instant `at` in a pipeline started at `base_time`; `None` for
    /// an instant before the pipeline started or before time zero, such as a drawing that
    /// belongs to an earlier recording.
    pub fn position_at(&self, at: MonotonicTime, base_time: u64) -> Option<Duration> {
        self.position(at.as_nanos().checked_sub(base_time)?)
    }

    /// Whether the screen has delivered a frame yet.
    pub fn video_started(&self) -> bool {
        self.video_started.load(Ordering::Acquire)
    }

    /// Becomes true when time zero is known.
    pub fn started(&self) -> watch::Receiver<bool> {
        self.started.subscribe()
    }

    /// How long the file is: up to the end of its last video frame.
    pub fn duration(&self) -> Duration {
        let frame = Duration::from_secs(1) / FRAMES_PER_SECOND;
        self.position(self.latest.load(Ordering::Acquire))
            .map_or(Duration::ZERO, |last| last + frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_zero_is_the_first_audio_after_the_screen_started() {
        let timing = Timing::new();

        // Audio before the first frame is dropped, and frames wait for time zero.
        assert!(!timing.admit_audio(90));
        assert!(!timing.admit_video(133));
        assert!(!*timing.started.borrow());

        // The next audio buffer becomes time zero, even with an earlier running time than the
        // frame that arrived first; that frame was dropped, so the file starts with this audio.
        assert!(timing.admit_audio(120));
        assert_eq!(timing.origin(), Some(120));
        assert!(*timing.started.borrow());

        // From then on all audio is kept, and video from time zero on.
        assert!(timing.admit_audio(141));
        assert!(!timing.admit_video(119));
        assert!(timing.admit_video(150));
        assert_eq!(timing.position(150), Some(Duration::from_nanos(30)));

        // A time before time zero, such as a drawing from an earlier take, has no position.
        assert_eq!(timing.position(119), None);
    }

    #[test]
    fn an_instant_before_the_pipeline_started_has_no_position() {
        // Time zero is the very first running time of the pipeline, which started at clock
        // instant 1000.
        let timing = Timing::new();
        assert!(!timing.admit_video(0));
        assert!(timing.admit_audio(0));

        // An instant from before the pipeline started, such as a late drawing from the previous
        // recording, is not placed at zero.
        assert_eq!(
            timing.position_at(MonotonicTime::from_nanos(999), 1000),
            None
        );
        assert_eq!(
            timing.position_at(MonotonicTime::from_nanos(1250), 1000),
            Some(Duration::from_nanos(250))
        );
    }
}
