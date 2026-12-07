//! Loudness normalization of speech.
//!
//! The built-in engine skips every 0.4 s in which no sample reaches -30 dBFS as silence, and a
//! quiet microphone records whole takes under that, so speech is brought to the level of normal
//! speech first.

/// The level speech is brought to, about -18 dBFS.
const TARGET_RMS: f32 = 4_000.0 / 32_768.0;

/// The most speech is turned up, 40 dB.
const MAX_GAIN: f32 = 100.0;

/// Raises `speech` so its level reaches [`TARGET_RMS`], and clips what the gain pushes past
/// full scale.
///
/// Louder speech is left as it is: turning it down could take a quiet word in it under the
/// engine's silence gate, which it cleared as recorded.
pub fn normalize(speech: &mut [f32]) {
    let power: f64 = speech
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum();
    if power == 0.0 {
        return;
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a level is far inside f32's range, and a take's sample count inside f64's \
                  exact integers"
    )]
    let level = (power / speech.len() as f64).sqrt() as f32;
    let gain = (TARGET_RMS / level).clamp(1.0, MAX_GAIN);
    for sample in speech {
        *sample = (*sample * gain).clamp(-1.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech at -48 dBFS is brought to the target.
    #[test]
    fn quiet_speech_reaches_the_target() {
        let mut speech: Vec<f32> = (0..100)
            .map(|index| if index % 2 == 0 { 0.004 } else { -0.004 })
            .collect();
        normalize(&mut speech);
        assert!((speech[0] - TARGET_RMS).abs() < 1e-6, "{}", speech[0]);
        assert!((speech[1] + TARGET_RMS).abs() < 1e-6, "{}", speech[1]);
    }

    /// Digital silence, and speech already louder than the target, are left alone, so a
    /// cough beside a quiet reply cannot turn the reply down.
    #[test]
    fn silence_and_loud_speech_are_left_alone() {
        let mut silence = vec![0.0; 100];
        normalize(&mut silence);
        assert!(silence.iter().all(|sample| *sample == 0.0));

        let mut cough_and_reply = vec![0.9; 20];
        cough_and_reply.extend([0.04; 80]);
        let recorded = cough_and_reply.clone();
        normalize(&mut cough_and_reply);
        assert_eq!(cough_and_reply, recorded);
    }
}
