//! When the desktop repaints, which is when to read the screen, and when to look again whether what
//! was read was finished.
//!
//! On NVIDIA, a read of the screen soon after the compositing manager has repainted it can see it
//! half painted: without the upper windows, a different picture altogether.
//! How soon depends on how busy the machine is, so no wait is long enough to rule it out.
//! Between two repaints a finished screen stays as it is, though, so one that looks different a
//! moment later was not finished.

use std::time::{Duration, Instant};

use color_eyre::eyre;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::damage::{ConnectionExt as _, Damage, ReportLevel};
use x11rb::protocol::xproto::Window;
use x11rb::rust_connection::RustConnection;

use crate::platform::FRAMES_PER_SECOND;

/// How far from a repaint to the next the screen is read, in tenths: late enough to be finished
/// as a rule, and early enough to look again before the next repaint.
const READ_AT: u32 = 3;

/// How far from a repaint to the next the screen is looked at again, in tenths.
const LOOK_AGAIN_AT: u32 = 6;

/// How long the video shows a frame.
const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / FRAMES_PER_SECOND as u64);

/// Reports closer together than this are of one repaint.
const ONE_REPAINT: Duration = Duration::from_millis(3);

/// A report that seems to have taken longer than this to be heard of was not stamped by the
/// monotonic clock, as the X servers in use do.
const LONGEST_DELAY: Duration = Duration::from_millis(500);

/// Follows the repaints of a screen on the connection that reads it.
pub(super) struct Repaints<'a> {
    connection: &'a RustConnection,
    damage: Damage,
    /// When the last repaint was.
    last: Option<Instant>,
    /// How long after the one before it that was, but no longer than a frame of the video.
    gap: Duration,
}

impl<'a> Repaints<'a> {
    /// Has the X server report the repaints of `root`.
    pub(super) fn follow(connection: &'a RustConnection, root: Window) -> eyre::Result<Self> {
        connection.damage_query_version(1, 1)?.reply()?;
        let damage = connection.generate_id()?;
        connection.damage_create(damage, root, ReportLevel::NON_EMPTY)?;
        Ok(Self {
            connection,
            damage,
            last: None,
            gap: PERIOD,
        })
    }

    /// Waits until the screen is worth reading again after the read at `asked`.
    pub(super) fn wait_to_read(&mut self, asked: Instant) -> eyre::Result<()> {
        self.wait(|repaints| next_read(asked, repaints.last, repaints.gap * READ_AT / 10))
    }

    /// Waits until an unfinished screen would look different from when it was read.
    pub(super) fn wait_to_look_again(&mut self) -> eyre::Result<()> {
        let now = Instant::now();
        let last = self.last;
        self.wait(|repaints| last.map_or(now, |last| last + repaints.gap * LOOK_AGAIN_AT / 10))
    }

    /// Waits until `when`, which what is heard meanwhile can move.
    fn wait(&mut self, when: impl Fn(&Self) -> Instant) -> eyre::Result<()> {
        loop {
            self.hear()?;
            let left = when(self).saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            let mut arriving = [PollFd::new(self.connection.stream(), PollFlags::IN)];
            match poll(&mut arriving, Some(&Timespec::try_from(left)?)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(err) => return Err(err.into()),
            }
        }
    }

    fn repainted(&mut self, at: Instant) {
        if let Some(last) = self.last {
            let gap = at.saturating_duration_since(last);
            if gap > ONE_REPAINT {
                self.gap = gap.min(PERIOD);
            }
        }
        self.last = Some(at);
    }

    /// Takes in what the X server has sent.
    fn hear(&mut self) -> eyre::Result<()> {
        while let Some(event) = self.connection.poll_for_event()? {
            match event {
                Event::DamageNotify(report) => {
                    let now = Instant::now();
                    self.repainted(now.checked_sub(delay(report.timestamp)).unwrap_or(now));
                    // The next repaint is reported only once this one is taken off.
                    self.connection
                        .damage_subtract(self.damage, x11rb::NONE, x11rb::NONE)?;
                }
                // The copy and the composites have no reply, so their errors arrive as events.
                Event::Error(err) => eyre::bail!("the X server failed to read the screen: {err:?}"),
                _ => {}
            }
        }
        self.connection.flush()?;
        Ok(())
    }
}

/// How long ago the X server's time was `stamp`.
///
/// A report can wait while a picture is copied out, and would then seem to be of a later repaint.
fn delay(stamp: u32) -> Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the X server's time is the monotonic clock's milliseconds, cut to 32 bits"
    )]
    let now = (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32;
    let delay = Duration::from_millis(u64::from(now.wrapping_sub(stamp)));
    if delay < LONGEST_DELAY {
        delay
    } else {
        Duration::ZERO
    }
}

/// When to read the screen after the read at `asked`, as far as is known when it was last
/// `repainted`: once per repaint, `settle` after it, and at the video's rate while nothing
/// repaints.
fn next_read(asked: Instant, repainted: Option<Instant>, settle: Duration) -> Instant {
    let repainted = repainted.filter(|repainted| *repainted > asked);
    let next = match repainted.map(|repainted| repainted + settle) {
        None => asked + PERIOD,
        // A screen that repaints faster than the video is not read for every repaint.
        Some(settled) if settled < asked + PERIOD / 2 => settled + PERIOD,
        Some(settled) => settled,
    };
    // One that never rests is read all the same.
    next.min(asked + PERIOD * 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The times of the reads, in milliseconds, of a screen that repaints at `repaints`, each
    /// `settle` after one.
    fn reads(repaints: &[f64], settle: Duration, until: f64) -> Vec<f64> {
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.0);
        let mut reads = vec![0.0];
        loop {
            let asked = reads[reads.len() - 1];
            // Each repaint heard of before the read is due moves it.
            let mut next = next_read(at(asked), None, settle);
            for repaint in repaints.iter().filter(|repaint| **repaint > asked) {
                if at(*repaint) >= next {
                    break;
                }
                next = next_read(at(asked), Some(at(*repaint)), settle);
            }
            let next = next.duration_since(start).as_secs_f64() * 1000.0;
            if next > until {
                return reads;
            }
            reads.push(next);
        }
    }

    /// How long after the last repaint, and before the next, each read but the first few is.
    fn margins(repaints: &[f64], reads: &[f64]) -> Vec<(f64, f64)> {
        let margins = reads.iter().skip(3).filter_map(|read| {
            let next = repaints.iter().position(|repaint| repaint > read)?;
            Some((read - repaints[next.checked_sub(1)?], repaints[next] - read))
        });
        margins.collect()
    }

    /// Whatever the desktop's rate and wherever the first read falls, each read is of a finished
    /// picture, well before the next, and a 60 Hz desktop is read once per repaint.
    #[test]
    fn reads_fall_between_repaints() {
        for rate in [60.0, 75.0, 100.0, 120.0, 144.0] {
            let gap = 1000.0 / rate;
            for phase in 0..10 {
                let repaints: Vec<f64> = (0..200)
                    .map(|index| (f64::from(index) + f64::from(phase) / 10.0) * gap)
                    .collect();
                let settle = Duration::from_secs_f64(gap / 1000.0).min(PERIOD) * READ_AT / 10;
                let reads = reads(&repaints, settle, 1000.0);
                for (after, before) in margins(&repaints, &reads) {
                    assert!(
                        after >= gap * 0.29 && before >= gap * 0.5,
                        "at {rate} Hz a read is {after} ms after a repaint and {before} ms before"
                    );
                }
                assert!(
                    (58..=125).contains(&reads.len()),
                    "{} reads a second at {rate} Hz",
                    reads.len()
                );
                if rate < 61.0 {
                    assert!(reads.len() <= 62, "{} reads for 60 repaints", reads.len());
                }
            }
        }
    }

    /// A still screen is read at the video's rate, for the pointer, and one that never rests is
    /// read all the same.
    #[test]
    fn a_still_and_a_restless_screen_are_read() {
        assert!((60..=61).contains(&reads(&[], PERIOD / 3, 1000.0).len()));
        let restless: Vec<f64> = (0..1000).map(f64::from).collect();
        assert!(reads(&restless, PERIOD / 3, 1000.0).len() >= 30);
    }
}
