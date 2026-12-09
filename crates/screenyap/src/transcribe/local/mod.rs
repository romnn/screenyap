//! The built-in speech recognizer, used when the endpoint keeps failing.
//!
//! It runs Whisper small through whisper.cpp, downloaded once with a pinned checksum.
//! Each piece of audio is first brought to the level of normal speech, everything Silero does not
//! find speech in is muted, and it is decoded in slices Whisper reads in one window.

mod download;
mod loudness;
mod speech;
mod whisper;

use std::ops::Range;
use std::path::{Path, PathBuf};

use color_eyre::eyre;

use super::audio::{SAMPLE_RATE, Speech};
use super::{Hints, Segment, Transcript, TranscriptOutcome};
use whisper::Whisper;

/// The longest slice decoded in one call, 28 s, under Whisper's 30 s window.
const LONGEST_SLICE: usize = 28 * SAMPLE_RATE as usize;

/// Transcribes `pieces` on this machine with the configured model and `hints`.
pub async fn transcribe(pieces: Vec<Speech>, model: &str, hints: &Hints) -> TranscriptOutcome {
    if model != whisper::MODEL_NAME {
        return TranscriptOutcome::Failed {
            reason: format!(
                "{model:?} is not a built-in model; the built-in engine runs {:?}",
                whisper::MODEL_NAME
            ),
        };
    }
    let Some(models) = model_dir() else {
        return TranscriptOutcome::Failed {
            reason: "the built-in engine has no cache folder to keep its model in".to_owned(),
        };
    };
    tracing::info!(model, "transcribing with the built-in engine");
    let whisper_model = match download::fetch(&models, &whisper::MODEL).await {
        Ok(path) => path,
        Err(err) => {
            return TranscriptOutcome::Failed {
                reason: format!("the built-in engine has no model: {err:#}"),
            };
        }
    };
    let detector = download::fetch(&models, &speech::MODEL)
        .await
        .inspect_err(|err| {
            tracing::warn!(
                ?err,
                "no speech detection model; transcribing all of the audio"
            );
        })
        .ok();
    let hints = hints.clone();
    let transcribed = tokio::task::spawn_blocking(move || {
        transcribe_blocking(pieces, &whisper_model, detector.as_deref(), &hints)
    })
    .await;
    match transcribed {
        Ok(Ok(transcript)) => TranscriptOutcome::Transcribed(transcript),
        Ok(Err(err)) => TranscriptOutcome::Failed {
            reason: format!("the built-in engine failed: {err:#}"),
        },
        Err(err) => TranscriptOutcome::Failed {
            reason: format!("the built-in engine stopped unexpectedly: {err}"),
        },
    }
}

fn transcribe_blocking(
    pieces: Vec<Speech>,
    model: &Path,
    detector: Option<&Path>,
    hints: &Hints,
) -> eyre::Result<Transcript> {
    let mut detector = detector.and_then(|path| {
        speech::Detector::load(path)
            .inspect_err(|err| {
                tracing::warn!(
                    ?err,
                    "speech detection failed to load; transcribing all of the audio"
                );
            })
            .ok()
    });
    let whisper = Whisper::load(model, hints)?;
    let mut segments = Vec::new();
    for Speech {
        mut samples,
        offset,
    } in pieces
    {
        let detected = detector.as_mut().map(|detector| detector.speech(&samples));
        let speech = to_transcribe(detected, samples.len());
        if speech.is_empty() {
            // Whisper writes text into noise raised to the level of speech.
            tracing::debug!(at = ?offset, "no speech detected in a piece of audio");
            continue;
        }
        prepare(&mut samples, &speech);
        for slice in slices(&speech) {
            let Some(audio) = samples.get(slice.clone()) else {
                continue;
            };
            let start = offset + Speech::duration_of(slice.start);
            segments.extend(whisper.decode(audio)?.into_iter().map(|heard| Segment {
                start: start + heard.start,
                end: start + heard.end,
                text: heard.text,
            }));
        }
    }
    Ok(Transcript {
        engine: format!("built-in whisper.cpp ({})", whisper::MODEL_NAME),
        segments,
    })
}

/// The stretches of a piece of `len` samples to transcribe: the speech detection `detected`,
/// none when it found none, or all of the piece when there was no detection or it failed.
fn to_transcribe(
    detected: Option<eyre::Result<Vec<Range<usize>>>>,
    len: usize,
) -> Vec<Range<usize>> {
    match detected {
        Some(Ok(speech)) => speech,
        Some(Err(err)) => {
            tracing::warn!(
                ?err,
                "speech detection failed; transcribing all of the piece"
            );
            std::iter::once(0..len).collect()
        }
        None => std::iter::once(0..len).collect(),
    }
}

/// The slices of a piece of `len` samples whisper decodes, each at most [`LONGEST_SLICE`] long.
///
/// Stretches of `speech` close enough together share a slice, cut at the pauses between them;
/// what lies between two slices is silence and not decoded.
/// A stretch longer than a slice is cut into slices of that length.
fn slices(speech: &[Range<usize>]) -> Vec<Range<usize>> {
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
    speech::mute_all_but(samples, stretches);
    for stretch in stretches {
        if let Some(speech) = samples.get_mut(stretch.clone()) {
            loudness::normalize(speech);
        }
    }
}

/// Where downloaded models are kept, in screenyap's cache.
fn model_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join("screenyap").join("models"))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A piece in which detection found no speech is not transcribed, while a piece detection
    /// could not judge is transcribed whole.
    #[test]
    fn only_a_piece_detection_heard_nothing_in_is_left_out() {
        let speech = std::iter::once(10..20).collect::<Vec<_>>();
        let whole = std::iter::once(0..100).collect::<Vec<_>>();
        assert_eq!(
            to_transcribe(Some(Ok(Vec::new())), 100),
            Vec::<Range<usize>>::new()
        );
        assert_eq!(to_transcribe(Some(Ok(speech.clone())), 100), speech);
        assert_eq!(to_transcribe(None, 100), whole);
        assert_eq!(
            to_transcribe(Some(Err(eyre::eyre!("inference failed"))), 100),
            whole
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
            slices(&speech),
            [second..10 * second, 30 * second..33 * second]
        );
    }

    /// Continuous speech longer than a window is cut at the window's length, so no call holds
    /// more than one.
    #[test]
    fn audio_without_pauses_is_cut_at_the_window_length() {
        let second = SAMPLE_RATE as usize;
        assert_eq!(
            slices(std::slice::from_ref(&(0..60 * second))),
            [
                0..28 * second,
                28 * second..56 * second,
                56 * second..60 * second
            ]
        );
        assert_eq!(
            slices(std::slice::from_ref(&(2 * second..42 * second))),
            [2 * second..30 * second, 30 * second..42 * second]
        );
    }
}
