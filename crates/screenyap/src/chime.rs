//! The chimes that mark a recording's start and stop: two short notes, rising to start and
//! falling to stop, as a WAV file that each platform plays.

use std::f64::consts::TAU;
use std::time::Duration;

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

/// Plays `chime`, logging rather than failing, since a recording goes on without it.
pub async fn announce(chime: Chime) {
    if let Err(err) = crate::platform::play(chime).await {
        tracing::warn!(?err, ?chime, "failed to play the chime");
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
    use super::*;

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
