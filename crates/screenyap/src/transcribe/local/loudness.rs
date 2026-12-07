//! Loudness normalization by the level of the speech.
//!
//! The built-in engine skips every 0.4 s in which no sample reaches -30 dBFS as silence, and a
//! quiet microphone records whole takes under that, so the speech is brought to the level of
//! normal speech first.
//! The level is measured on the speech alone, which Silero found, so pauses and the noise
//! between words neither lower nor raise it.

use std::ops::Range;

/// The level the speech is brought to, about -18 dBFS.
const TARGET_RMS: f32 = 4_000.0 / 32_768.0;

/// The most the speech is turned up, 40 dB, and down, 20 dB.
const MAX_GAIN: f32 = 100.0;
const MIN_GAIN: f32 = 0.1;

/// Scales `samples` so the stretches of `speech` in them reach [`TARGET_RMS`], and clips what
/// the gain pushes past full scale.
pub fn normalize(samples: &mut [f32], speech: &[Range<usize>]) {
    let (power, count) = speech
        .iter()
        .flat_map(|stretch| samples.get(stretch.clone()).unwrap_or_default())
        .fold((0.0_f64, 0_usize), |(power, count), sample| {
            (power + f64::from(*sample) * f64::from(*sample), count + 1)
        });
    if power == 0.0 {
        return;
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a level is far inside f32's range, and a take's sample count inside f64's \
                  exact integers"
    )]
    let level = (power / count as f64).sqrt() as f32;
    let gain = (TARGET_RMS / level).clamp(MIN_GAIN, MAX_GAIN);
    tracing::debug!(gain, "normalized the loudness of the speech");
    for sample in samples {
        *sample = (*sample * gain).clamp(-1.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech at -48 dBFS is brought to the target, measured on the speech alone, and the
    /// whole piece is scaled alike.
    #[test]
    fn quiet_speech_reaches_the_target() {
        let mut samples = vec![0.001; 100];
        samples.extend((0..100).map(|index| if index % 2 == 0 { 0.004 } else { -0.004 }));
        let speech = 100..200;
        normalize(&mut samples, &[speech]);
        let gain = TARGET_RMS / 0.004;
        assert!(
            (samples[150] - 0.004 * gain).abs() < 1e-6,
            "{}",
            samples[150]
        );
        assert!((samples[0] - 0.001 * gain).abs() < 1e-6, "{}", samples[0]);
    }

    /// A take without speech, or with only digital silence in it, is left alone.
    #[test]
    fn no_speech_is_left_alone() {
        let mut samples = vec![0.01; 100];
        normalize(&mut samples, &[]);
        assert!(
            samples
                .iter()
                .all(|sample| (*sample - 0.01).abs() < f32::EPSILON)
        );

        let mut silence = vec![0.0; 100];
        let everything = 0..100;
        normalize(&mut silence, &[everything]);
        assert!(silence.iter().all(|sample| *sample == 0.0));
    }
}
