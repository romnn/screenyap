//! The capture's timeline: time zero of the file, the pauses cut out of it, and where a running
//! time lands in it.
//!
//! A running time is a capture clock's time, in nanoseconds, since the capture's base time:
//! the pipeline's running time on Linux, and the host clock with a base time of zero on macOS.
//! A pause is a stretch of running time the file leaves out: samples in it are dropped, and
//! every later time lands earlier in the file by the time paused before it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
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
    /// The stretches cut out of the file, in order.
    pauses: Mutex<Vec<Pause>>,
    /// The stretch in which the microphone is silenced: the start chime, which it hears.
    ///
    /// Unlike a pause it leaves every time as it is.
    muted: Mutex<Option<Pause>>,
}

/// A stretch of running time the file leaves out, or in which it is silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pause {
    from: u64,
    /// `None` while the pause lasts.
    until: Option<u64>,
}

impl Pause {
    fn contains(self, running: u64) -> bool {
        running >= self.from && self.until.is_none_or(|until| running < until)
    }
}

impl Timing {
    pub fn new() -> Self {
        Self {
            video_started: AtomicBool::new(false),
            origin: AtomicU64::new(UNSET),
            latest: AtomicU64::new(0),
            started: watch::Sender::new(false),
            pauses: Mutex::new(Vec::new()),
            muted: Mutex::new(None),
        }
    }

    /// Silences the microphone from running time `at` until [`Timing::unmute`].
    pub fn mute(&self, at: u64) {
        *self.muted.lock() = Some(Pause {
            from: at,
            until: None,
        });
    }

    /// Lets the microphone be heard again from running time `at`.
    pub fn unmute(&self, at: u64) {
        if let Some(muted) = self.muted.lock().as_mut() {
            muted.until = Some(at);
        }
    }

    /// The part of the running times `from..until` in which the microphone is silenced.
    pub fn muted(&self, from: u64, until: u64) -> Option<(u64, u64)> {
        let muted = (*self.muted.lock())?;
        let start = muted.from.max(from);
        let end = muted.until.unwrap_or(u64::MAX).min(until);
        (start < end).then_some((start, end))
    }

    /// Leaves out everything from running time `at` until [`Timing::resume`]; does nothing while
    /// already paused.
    pub fn pause(&self, at: u64) {
        let mut pauses = self.pauses.lock();
        if pauses.last().is_none_or(|last| last.until.is_some()) {
            pauses.push(Pause {
                from: at,
                until: None,
            });
        }
    }

    /// Ends the pause at running time `at`; does nothing when not paused.
    pub fn resume(&self, at: u64) {
        if let Some(last) = self.pauses.lock().last_mut()
            && last.until.is_none()
        {
            last.until = Some(at.max(last.from));
        }
    }

    /// The stretches of the running times `from..until` the file keeps, in order; empty when a
    /// cut covers all of it.
    pub fn kept(&self, from: u64, until: u64) -> Vec<(u64, u64)> {
        let mut kept = Vec::new();
        let mut start = from;
        for pause in self.pauses.lock().iter() {
            if pause.from >= until {
                break;
            }
            let end = pause.until.unwrap_or(u64::MAX);
            if end <= start {
                continue;
            }
            if pause.from > start {
                kept.push((start, pause.from));
            }
            start = end;
            if start >= until {
                return kept;
            }
        }
        kept.push((start, until));
        kept
    }

    /// The running time `running` would have without the pauses before it, which is where it
    /// lands in the file; `None` inside a pause.
    pub fn unpaused(&self, running: u64) -> Option<u64> {
        let mut paused = 0;
        for pause in self.pauses.lock().iter() {
            if pause.contains(running) {
                return None;
            }
            if let Some(until) = pause.until
                && until <= running
            {
                paused += until - pause.from;
            }
        }
        Some(running - paused)
    }

    /// Where running time `running` lands in the file, or inside a pause, where the pause
    /// began: the last time the file keeps at or before it.
    #[allow(
        dead_code,
        reason = "only the macOS writer ends its file at a cut itself; GStreamer's ends at its \
                  last buffer"
    )]
    pub fn kept_until(&self, running: u64) -> u64 {
        let mut cut_before = 0;
        for pause in self.pauses.lock().iter() {
            if pause.contains(running) {
                return pause.from - cut_before;
            }
            if let Some(until) = pause.until
                && until <= running
            {
                cut_before += until - pause.from;
            }
        }
        running - cut_before
    }

    /// Time zero of the file, as a running time, once known.
    pub fn origin(&self) -> Option<u64> {
        let origin = self.origin.load(Ordering::Acquire);
        (origin != UNSET).then_some(origin)
    }

    /// Whether a video frame belongs in the file, given its running time moved back by the
    /// cuts before it ([`Timing::unpaused`]).
    pub fn admit_video(&self, unpaused: u64) -> bool {
        self.video_started.store(true, Ordering::Release);
        let kept = self.origin().is_some_and(|origin| unpaused >= origin);
        if kept {
            self.latest.fetch_max(unpaused, Ordering::AcqRel);
        }
        kept
    }

    /// Whether an audio buffer with running time `running` belongs in the file; the first one
    /// after the screen started becomes time zero.
    ///
    /// Audio buffers arrive in order on one streaming thread, so every later buffer is kept,
    /// apart from what [`Timing::kept`] cuts out of it.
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

    /// The file position of a running time already moved back by the cuts before it; `None`
    /// before time zero is known and for any time before it.
    pub fn file_position(&self, unpaused: u64) -> Option<Duration> {
        unpaused
            .checked_sub(self.origin()?)
            .map(Duration::from_nanos)
    }

    /// The file position of running time `running`; `None` before time zero is known, for any
    /// time before it, and inside a pause.
    pub fn position(&self, running: u64) -> Option<Duration> {
        self.file_position(self.unpaused(running)?)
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
    #[allow(
        dead_code,
        reason = "only macOS waits for it; a Linux take starts with the encoder's first frame"
    )]
    pub fn started(&self) -> watch::Receiver<bool> {
        self.started.subscribe()
    }

    /// How long the file is: up to the end of its last video frame.
    #[allow(
        dead_code,
        reason = "the macOS writer reports the end it gave its file instead"
    )]
    pub fn duration(&self) -> Duration {
        let frame = Duration::from_secs(1) / FRAMES_PER_SECOND;
        self.file_position(self.latest.load(Ordering::Acquire))
            .map_or(Duration::ZERO, |last| last + frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A time inside a pause keeps up to where the pause began, moved back by the pauses before
    /// it; a time outside one lands where `unpaused` puts it.
    #[test]
    fn a_time_inside_a_pause_keeps_up_to_its_start() {
        let timing = Timing::new();
        timing.pause(100);
        timing.resume(150);
        timing.pause(300);
        assert_eq!(timing.kept_until(120), 100);
        assert_eq!(timing.kept_until(200), 150);
        assert_eq!(timing.kept_until(400), 250);
    }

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

    #[test]
    fn a_pause_is_cut_out_of_the_file() {
        let timing = Timing::new();
        assert!(!timing.admit_video(0));
        assert!(timing.admit_audio(100));
        assert!(timing.admit_video(150));

        // From 200 to 500 is cut: times in it have no place in the file.
        timing.pause(200);
        assert_eq!(timing.unpaused(250), None);
        assert_eq!(timing.position(300), None);
        timing.resume(500);

        // Later times land 300 earlier, and earlier times stay where they were.
        assert_eq!(timing.unpaused(520), Some(220));
        assert!(timing.admit_video(220));
        assert_eq!(timing.position(520), Some(Duration::from_nanos(120)));
        assert_eq!(timing.position(150), Some(Duration::from_nanos(50)));

        // A second pause adds up with the first, and the file's length leaves both out.
        timing.pause(600);
        timing.pause(650);
        timing.resume(700);
        assert_eq!(timing.unpaused(800), Some(400));
        assert!(timing.admit_video(400));
        assert_eq!(timing.position(800), Some(Duration::from_nanos(300)));
        assert_eq!(timing.position(650), None);
        let frame = Duration::from_secs(1) / FRAMES_PER_SECOND;
        assert_eq!(timing.duration(), Duration::from_nanos(300) + frame);
    }

    /// Muting covers its own stretch and moves no time.
    #[test]
    fn muting_moves_no_time() {
        let timing = Timing::new();
        assert_eq!(timing.muted(0, 1_000), None);
        timing.mute(200);
        assert_eq!(timing.muted(100, 300), Some((200, 300)));
        timing.unmute(500);
        assert_eq!(timing.muted(100, 900), Some((200, 500)));
        assert_eq!(timing.muted(500, 900), None);
        assert_eq!(timing.unpaused(600), Some(600));
    }

    #[test]
    fn resuming_without_a_pause_changes_nothing() {
        let timing = Timing::new();
        timing.resume(100);
        assert_eq!(timing.unpaused(150), Some(150));
    }

    #[test]
    fn an_audio_buffer_keeps_what_is_outside_the_pauses() {
        let timing = Timing::new();
        timing.pause(200);
        timing.resume(500);
        // Before, across the start, inside, across the end, and after a pause.
        assert_eq!(timing.kept(100, 150), [(100, 150)]);
        assert_eq!(timing.kept(150, 250), [(150, 200)]);
        assert_eq!(timing.kept(250, 300), []);
        assert_eq!(timing.kept(450, 550), [(500, 550)]);
        // A pause inside one buffer keeps both ends.
        assert_eq!(timing.kept(100, 600), [(100, 200), (500, 600)]);
        // A pause that has not ended cuts everything from its start.
        timing.pause(700);
        assert_eq!(timing.kept(650, 750), [(650, 700)]);
        assert_eq!(timing.kept(750, 800), []);
    }
}
