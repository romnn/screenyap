//! The chimes that mark a recording's start and stop: two short notes, rising to start and
//! falling to stop, as a WAV file that each platform plays.

use std::f64::consts::TAU;
use std::time::Duration;

use color_eyre::eyre;
use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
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
pub struct Chimes(mpsc::UnboundedSender<Request>);

struct Request {
    chime: Chime,
    /// Keeps the microphone from hearing the chime.
    muted: Option<Muted>,
}

impl Chimes {
    /// Starts the player, which runs until every handle to it is gone.
    #[must_use]
    pub fn new() -> Self {
        let (requests, queue) = mpsc::unbounded_channel();
        tokio::spawn(play_in_turn(queue, |chime, superseded| {
            crate::platform::play(chime, superseded).boxed()
        }));
        Self(requests)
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
        if self.0.send(Request { chime, muted }).is_err() {
            tracing::warn!(?chime, "the chimes' player stopped");
        }
    }
}

/// Plays each chime in `queue` with `play`, which gives up one that has not sounded yet when the
/// future it gets resolves: once the next chime is asked for.
///
/// A chime that fails is logged, since a recording goes on without it.
async fn play_in_turn(
    mut queue: mpsc::UnboundedReceiver<Request>,
    play: impl for<'a> Fn(Chime, BoxFuture<'a, ()>) -> BoxFuture<'a, eyre::Result<()>>,
) {
    let mut next = queue.recv().await;
    while let Some(Request { chime, muted }) = next {
        let mut newer = None;
        let superseded = async {
            newer = queue.recv().await;
            if newer.is_none() {
                std::future::pending::<()>().await;
            }
        };
        if let Err(err) = play(chime, superseded.boxed()).await {
            tracing::warn!(?err, ?chime, "failed to play the chime");
        }
        drop(muted);
        next = match newer {
            Some(newer) => Some(newer),
            None => queue.recv().await,
        };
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
    use std::sync::Arc;

    use parking_lot::Mutex;

    use super::*;

    /// Plays `asked`, each a chime and when it is asked for, on an output that takes `opening` to
    /// open, and returns when each chime began to sound.
    async fn heard(asked: &[(Chime, Duration)], opening: Duration) -> Vec<(Chime, Duration)> {
        let began = tokio::time::Instant::now();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let (requests, queue) = mpsc::unbounded_channel();
        let player = tokio::spawn(play_in_turn(queue, {
            let heard = Arc::clone(&heard);
            move |chime, superseded| {
                let heard = Arc::clone(&heard);
                async move {
                    tokio::select! {
                        () = superseded => return Ok(()),
                        () = tokio::time::sleep(opening) => {}
                    }
                    heard.lock().push((chime, began.elapsed()));
                    tokio::time::sleep(Chime::duration()).await;
                    Ok(())
                }
                .boxed()
            }
        }));
        for &(chime, at) in asked {
            tokio::time::sleep_until(began + at).await;
            assert!(requests.send(Request { chime, muted: None }).is_ok());
        }
        drop(requests);
        assert!(player.await.is_ok());
        heard.lock().clone()
    }

    /// Whichever chime is overtaken before it sounds stays silent: a start by its own stop, and a
    /// stop by the next take's start.
    #[tokio::test(start_paused = true)]
    async fn a_chime_overtaken_before_it_sounds_never_does() {
        let opening = Duration::from_millis(500);
        for (first, second) in [(Chime::Start, Chime::Stop), (Chime::Stop, Chime::Start)] {
            let asked = [
                (first, Duration::ZERO),
                (second, Duration::from_millis(200)),
            ];
            assert_eq!(
                heard(&asked, opening).await,
                [(second, Duration::from_millis(700))]
            );
        }
    }

    /// A take stopped while its start chime sounds has both chimes, one after the other.
    #[tokio::test(start_paused = true)]
    async fn a_chime_that_sounds_is_heard_out() {
        let asked = [
            (Chime::Start, Duration::ZERO),
            (Chime::Stop, Duration::from_millis(100)),
        ];
        let heard = heard(&asked, Duration::from_millis(10)).await;
        assert_eq!(
            heard,
            [
                (Chime::Start, Duration::from_millis(10)),
                (Chime::Stop, Duration::from_millis(20) + Chime::duration()),
            ]
        );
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
