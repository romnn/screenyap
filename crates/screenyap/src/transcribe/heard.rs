//! What the engines hear: only the speech, at the level of normal speech, in slices Whisper
//! reads in one window.
//!
//! Whisper writes text nobody said into pauses and noise, and conditions each 30 s window on
//! the text before it, so one window that went wrong seeds the next with what it repeats.
//! Both engines therefore get the same slices, each decoded on its own.

use std::ops::Range;

use super::audio::{SAMPLE_RATE, Speech};
use super::loudness;

/// The longest slice, 28 s, under Whisper's 30 s window.
const LONGEST_SLICE: usize = 28 * SAMPLE_RATE as usize;

/// A slice of speech an engine transcribes on its own, at most [`LONGEST_SLICE`] long.
///
/// Only [`slices`] makes one, so no engine can be handed audio that did not go through it.
#[derive(Debug)]
pub struct Slice(Speech);

impl Slice {
    /// The slice's audio, placed at its own time in the video.
    #[must_use]
    pub fn speech(&self) -> &Speech {
        &self.0
    }
}

/// A piece of audio with the speech detection found in it.
#[derive(Debug)]
pub struct Detected {
    pub piece: Speech,
    /// The stretches of speech, as sample ranges in order, or `None` when detection could not
    /// run.
    pub speech: Option<Vec<Range<usize>>>,
}

/// The slices of `pieces` the engines transcribe.
///
/// Detected speech is heard alone, everything else muted, each stretch raised to the level of
/// normal speech.
/// A piece detection could not judge is heard whole and as recorded: raising it would raise its
/// noise too, which Whisper writes text into.
/// A piece in which detection found no speech yields no slice, for the same reason.
pub fn slices(pieces: Vec<Detected>) -> Vec<Slice> {
    let mut heard = Vec::new();
    for Detected { mut piece, speech } in pieces {
        let speech = match speech {
            Some(speech) => {
                prepare(&mut piece.samples, &speech);
                speech
            }
            None => std::iter::once(0..piece.samples.len()).collect(),
        };
        if speech.is_empty() {
            tracing::debug!(at = ?piece.offset, "no speech detected in a piece of audio");
        }
        heard.extend(cut(&speech).into_iter().filter_map(|slice| {
            Some(Slice(Speech {
                samples: piece.samples.get(slice.clone())?.to_vec(),
                offset: piece.offset + Speech::duration_of(slice.start),
            }))
        }));
    }
    heard
}

/// The slices of a piece to transcribe, each at most [`LONGEST_SLICE`] long.
///
/// Stretches of `speech` close enough together share a slice, cut at the pauses between them;
/// what lies between two slices is silence and not transcribed.
/// A stretch longer than a slice is cut into slices of that length.
fn cut(speech: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut joined: Vec<Range<usize>> = Vec::new();
    for stretch in speech {
        match joined.last_mut() {
            Some(slice) if stretch.end.saturating_sub(slice.start) <= LONGEST_SLICE => {
                slice.end = slice.end.max(stretch.end);
            }
            _ => joined.push(stretch.clone()),
        }
    }
    joined
        .into_iter()
        .flat_map(|slice| {
            slice
                .clone()
                .step_by(LONGEST_SLICE)
                .map(move |start| start..(start + LONGEST_SLICE).min(slice.end))
        })
        .collect()
}

/// Mutes everything in `samples` that is not speech and brings each stretch of speech to the
/// level of normal speech.
fn prepare(samples: &mut [f32], stretches: &[Range<usize>]) {
    let kept: usize = stretches.iter().map(ExactSizeIterator::len).sum();
    tracing::debug!(
        stretches = stretches.len(),
        speech = ?Speech::duration_of(kept),
        of = ?Speech::duration_of(samples.len()),
        "detected speech"
    );
    mute_all_but(samples, stretches);
    for stretch in stretches {
        if let Some(speech) = samples.get_mut(stretch.clone()) {
            loudness::normalize(speech);
        }
    }
}

/// Mutes everything in `samples` outside the stretches of `speech`, which are in order.
fn mute_all_but(samples: &mut [f32], speech: &[Range<usize>]) {
    let mut start = 0;
    for stretch in speech {
        if let Some(gap) = samples.get_mut(start..stretch.start.max(start)) {
            gap.fill(0.0);
        }
        start = start.max(stretch.end);
    }
    if let Some(rest) = samples.get_mut(start..) {
        rest.fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Only the samples inside the stretches of speech keep their value.
    #[test]
    fn everything_outside_the_speech_is_muted() {
        let mut samples = vec![1.0; 10];
        mute_all_but(&mut samples, &[1..3, 6..8]);
        assert_eq!(samples, [0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0]);
    }

    /// Two stretches of speech at different levels each reach the level of normal speech,
    /// and what lies outside them is muted.
    #[test]
    fn each_stretch_of_speech_is_raised_on_its_own_and_the_rest_muted() {
        let mut samples = vec![0.01; 10];
        samples.extend([0.002, -0.002, 0.002, -0.002]);
        samples.extend([0.01; 3]);
        samples.extend([0.02, -0.02]);
        let quiet = 10..14;
        let loud = 17..19;
        prepare(&mut samples, &[quiet, loud]);

        let level = 4_000.0 / 32_768.0;
        let expected: Vec<f32> = [0.0; 10]
            .into_iter()
            .chain([level, -level, level, -level])
            .chain([0.0; 3])
            .chain([level, -level])
            .collect();
        for (sample, expected) in samples.iter().zip(&expected) {
            assert!((sample - expected).abs() < 1e-6, "{samples:?}");
        }
    }

    /// A piece in which detection found no speech is not heard, detected speech is heard
    /// raised and at its own time in the video, and a piece detection could not judge is heard
    /// whole and as recorded.
    #[test]
    fn only_a_piece_detection_heard_nothing_in_is_left_out() {
        let second = SAMPLE_RATE as usize;
        let piece = |offset| Speech {
            samples: vec![0.01; 10 * second],
            offset: Duration::from_secs(offset),
        };
        let heard = slices(vec![
            Detected {
                piece: piece(0),
                speech: Some(Vec::new()),
            },
            Detected {
                piece: piece(20),
                speech: Some(std::iter::once(2 * second..3 * second).collect()),
            },
            Detected {
                piece: piece(40),
                speech: None,
            },
        ]);
        let placed: Vec<(Duration, usize, f32)> = heard
            .iter()
            .map(Slice::speech)
            .map(|speech| (speech.offset, speech.samples.len(), speech.samples[0]))
            .collect();
        let level = 4_000.0 / 32_768.0;
        assert_eq!(
            placed,
            [
                (Duration::from_secs(22), second, level),
                (Duration::from_secs(40), 10 * second, 0.01)
            ]
        );
    }

    /// Stretches of speech share a slice while it stays within one window, and a new slice
    /// starts at the pause before a stretch that would make it longer.
    #[test]
    fn stretches_share_a_slice_until_it_would_outgrow_a_window() {
        let second = SAMPLE_RATE as usize;
        let speech = [
            second..5 * second,
            6 * second..10 * second,
            30 * second..33 * second,
        ];
        assert_eq!(
            cut(&speech),
            [second..10 * second, 30 * second..33 * second]
        );
    }

    /// Continuous speech longer than a window is cut at the window's length, so no slice holds
    /// more than one.
    #[test]
    fn audio_without_pauses_is_cut_at_the_window_length() {
        let second = SAMPLE_RATE as usize;
        assert_eq!(
            cut(std::slice::from_ref(&(0..60 * second))),
            [
                0..28 * second,
                28 * second..56 * second,
                56 * second..60 * second
            ]
        );
        assert_eq!(
            cut(std::slice::from_ref(&(2 * second..42 * second))),
            [2 * second..30 * second, 30 * second..42 * second]
        );
    }
}
