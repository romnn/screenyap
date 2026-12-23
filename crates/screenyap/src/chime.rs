//! The chimes that mark a recording's start and stop: two short notes, rising to start and
//! falling to stop, as a WAV file that each platform plays.

use std::f64::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use color_eyre::eyre;
use tokio::sync::mpsc;

use crate::platform::Muted;

/// Samples per second.
const RATE: u32 = 48_000;

/// E5 and A5, a fourth apart.
const LOW_HZ: f64 = 659.25;
const HIGH_HZ: f64 = 880.0;

/// When the second note starts, in seconds after the first.
const SECOND_NOTE_AT: f64 = 0.08;

/// How long each note rings until it has faded out, in seconds.
const NOTE_LENGTH: f64 = 0.2;

/// The peak level, a quarter of full scale, so the chime never startles.
const LEVEL: f64 = 0.25;

/// Plays every chime, one at a time and in order, beside the recordings, which never wait for it.
///
/// The audio output can take a second to open, by when the recording may have stopped: a chime
/// that has not sounded yet when the next is asked for is out of date and never does.
#[derive(Clone, Debug)]
pub struct Chimes {
    requests: mpsc::UnboundedSender<Request>,
    /// The number of the last chime asked for.
    latest: Arc<AtomicU64>,
}

struct Request {
    chime: Chime,
    turn: Turn,
    /// Keeps the microphone from hearing the chime.
    muted: Option<Muted>,
}

/// A chime's place among those asked for.
#[derive(Clone, Debug)]
pub struct Turn {
    number: u64,
    latest: Arc<AtomicU64>,
}

impl Turn {
    /// Whether no newer chime has been asked for; a player asks right before the chime sounds.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.latest.load(Ordering::Acquire) == self.number
    }
}

impl Chimes {
    /// Starts the player, which runs until every handle to it is gone.
    #[must_use]
    pub fn new() -> Self {
        Self::played_by(crate::platform::play)
    }

    fn played_by<F, P>(play: F) -> Self
    where
        F: Fn(Chime, Turn) -> P + Send + Sync + 'static,
        P: Future<Output = eyre::Result<()>> + Send,
    {
        let (requests, mut queue) = mpsc::unbounded_channel::<Request>();
        tokio::spawn(async move {
            // The microphone hears again after each round, once the chime is over.
            while let Some(Request {
                chime,
                turn,
                muted: _muted,
            }) = queue.recv().await
            {
                if turn.is_current()
                    && let Err(err) = play(chime, turn).await
                {
                    // A recording goes on without its chime.
                    tracing::warn!(?err, ?chime, "failed to play the chime");
                }
            }
        });
        Self {
            requests,
            latest: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Says that a take records, with its microphone `muted` until the chime is over.
    pub fn started(&self, muted: Muted) {
        self.ask(Chime::Start, Some(muted));
    }

    /// Says that a take has stopped.
    pub fn stopped(&self) {
        self.ask(Chime::Stop, None);
    }

    fn ask(&self, chime: Chime, muted: Option<Muted>) {
        let turn = Turn {
            number: self.latest.fetch_add(1, Ordering::AcqRel) + 1,
            latest: Arc::clone(&self.latest),
        };
        let request = Request { chime, turn, muted };
        if self.requests.send(request).is_err() {
            tracing::warn!(?chime, "the chimes' player stopped");
        }
    }
}

/// A recording starting or stopping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chime {
    Start,
    Stop,
}

impl Chime {
    /// How long the chime plays.
    #[must_use]
    pub fn duration() -> Duration {
        Duration::from_secs_f64(SECOND_NOTE_AT + NOTE_LENGTH)
    }

    /// The chime as a 16-bit mono WAV file.
    #[must_use]
    pub fn wav(self) -> Vec<u8> {
        let (first, second) = match self {
            Self::Start => (LOW_HZ, HIGH_HZ),
            Self::Stop => (HIGH_HZ, LOW_HZ),
        };
        let samples = samples(first, second);
        let data_len = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
        let mut wav = Vec::with_capacity(44 + samples.len() * 2);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        // A 16-byte PCM format block: format 1, one channel, the rate, the byte rate, the
        // block size and the bits per sample.
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&RATE.to_le_bytes());
        wav.extend_from_slice(&(RATE * 2).to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    }
}

/// Two notes, the second starting while the first fades, each a sine with a little of its
/// octave, a 5 ms attack and an exponential decay.
fn samples(first: f64, second: f64) -> Vec<i16> {
    let total = Chime::duration().as_secs_f64();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a fraction of a second at 48 kHz is a small positive count"
    )]
    let count = (total * f64::from(RATE)).round() as usize;
    (0..count)
        .map(|index| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "sample indices are far below f64's exact integer range"
            )]
            let time = index as f64 / f64::from(RATE);
            let value = note(first, time) + note(second, time - SECOND_NOTE_AT);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the value is clamped to i16's range first"
            )]
            let sample = (value * LEVEL * f64::from(i16::MAX))
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            sample
        })
        .collect()
}

/// One note `time` seconds after it starts, between -1 and 1; silent before and after it.
fn note(frequency: f64, time: f64) -> f64 {
    if !(0.0..NOTE_LENGTH).contains(&time) {
        return 0.0;
    }
    let attack = (time / 0.005).min(1.0);
    let decay = (-time / 0.04).exp();
    let tone = (TAU * frequency * time).sin() + 0.25 * (TAU * 2.0 * frequency * time).sin();
    attack * decay * tone / 1.25
}

#[cfg(test)]
mod tests {
    use tokio::sync::Semaphore;

    use super::*;

    /// An audio output that opens, and finishes a chime, when the test lets it.
    struct Output {
        chimes: Chimes,
        opening: mpsc::UnboundedReceiver<Chime>,
        opened: Arc<Semaphore>,
        sounding: mpsc::UnboundedReceiver<Chime>,
        finished: Arc<Semaphore>,
    }

    impl Output {
        fn new() -> Self {
            let (opens, opening) = mpsc::unbounded_channel();
            let (sounds, sounding) = mpsc::unbounded_channel();
            let (opened, finished) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
            let chimes = Chimes::played_by({
                let (opened, finished) = (Arc::clone(&opened), Arc::clone(&finished));
                move |chime, turn| {
                    let (opens, sounds) = (opens.clone(), sounds.clone());
                    let (opened, finished) = (Arc::clone(&opened), Arc::clone(&finished));
                    async move {
                        opens.send(chime)?;
                        opened.acquire().await?.forget();
                        if turn.is_current() {
                            sounds.send(chime)?;
                            finished.acquire().await?.forget();
                        }
                        Ok(())
                    }
                }
            });
            Self {
                chimes,
                opening,
                opened,
                sounding,
                finished,
            }
        }
    }

    /// Chimes overtaken before they sound stay silent, whether the output was opening for them or
    /// they still waited behind another.
    #[tokio::test]
    async fn only_the_newest_waiting_chime_sounds() {
        let mut output = Output::new();
        // Lets a chime that should have stayed silent end, so the test goes on and says so.
        output.finished.add_permits(4);
        output.chimes.ask(Chime::Start, None);
        assert_eq!(output.opening.recv().await, Some(Chime::Start));
        output.chimes.ask(Chime::Stop, None);
        output.chimes.ask(Chime::Start, None);
        output.chimes.ask(Chime::Stop, None);

        // The first finds itself overtaken, and the output next opens for the last.
        output.opened.add_permits(1);
        assert_eq!(output.opening.recv().await, Some(Chime::Stop));
        assert!(output.sounding.try_recv().is_err());
        output.opened.add_permits(1);
        assert_eq!(output.sounding.recv().await, Some(Chime::Stop));
        assert!(output.opening.try_recv().is_err());
    }

    /// A take stopped while its start chime sounds has both, one after the other.
    #[tokio::test]
    async fn a_chime_that_sounds_is_heard_out() {
        let mut output = Output::new();
        output.opened.add_permits(2);
        output.chimes.ask(Chime::Start, None);
        assert_eq!(output.sounding.recv().await, Some(Chime::Start));
        output.chimes.ask(Chime::Stop, None);
        tokio::task::yield_now().await;
        assert!(output.sounding.try_recv().is_err());
        output.finished.add_permits(1);
        assert_eq!(output.sounding.recv().await, Some(Chime::Stop));
    }

    /// The 16-bit samples of a WAV file this module wrote.
    fn pcm(wav: &[u8]) -> Vec<i16> {
        let (pairs, _) = wav[44..].as_chunks::<2>();
        pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect()
    }

    /// Zero crossings per second over `samples`, twice the frequency of a pure tone.
    #[expect(clippy::cast_precision_loss, reason = "the counts are small")]
    fn crossings_per_second(samples: &[i16]) -> f64 {
        let crossings = samples
            .windows(2)
            .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
            .count();
        crossings as f64 / (samples.len() as f64 / f64::from(RATE))
    }

    #[test]
    fn the_wav_header_describes_its_samples() {
        let wav = Chime::Start.wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            RATE
        );
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(data_len as usize, wav.len() - 44);
        assert_eq!(
            u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]) as usize,
            wav.len() - 8
        );
    }

    /// The start chime rises and the stop chime falls, and both fade out without clipping.
    #[test]
    fn start_rises_stop_falls_and_both_fade_out() {
        for (chime, rises) in [(Chime::Start, true), (Chime::Stop, false)] {
            let samples = pcm(&chime.wav());
            // The first note alone, and the second once the first has faded.
            let first = crossings_per_second(&samples[..3_000]);
            let second = crossings_per_second(&samples[6_000..9_000]);
            assert_eq!(second > first, rises, "{chime:?}: {first} then {second}");

            let peak = samples.iter().map(|sample| sample.unsigned_abs()).max();
            assert!(
                peak < Some(i16::MAX.unsigned_abs() / 3),
                "{chime:?} peaks at {peak:?}"
            );
            let tail = samples[samples.len() - 100..]
                .iter()
                .map(|sample| sample.unsigned_abs())
                .max();
            assert!(tail < Some(200), "{chime:?} ends at {tail:?}");
        }
    }
}
