//! The built-in speech recognizer, used when the endpoint keeps failing.
//!
//! It runs whisper.cpp through Clipy's `clipy-local-stt`, which downloads the model once with a
//! pinned checksum.
//! Each piece of audio is first brought to the level of normal speech, and everything Silero
//! does not find speech in is muted.

mod loudness;
mod speech;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clipy_local_stt::{CancelToken, LocalModelId, SttError};
use color_eyre::eyre;

use super::audio::{SAMPLE_RATE, Speech};
use super::{Segment, Transcript, TranscriptOutcome};

/// Transcribes `speech` on this machine with the configured model.
pub async fn transcribe(pieces: Vec<Speech>, model: &str) -> TranscriptOutcome {
    let Some(model) = LocalModelId::parse(model) else {
        return TranscriptOutcome::Failed {
            reason: format!("{model:?} is not a built-in model"),
        };
    };
    tracing::info!(?model, "transcribing with the built-in engine");
    let detector = match model_dir() {
        Some(models) => speech::model(&models)
            .await
            .inspect_err(|err| {
                tracing::warn!(
                    ?err,
                    "no speech detection model; transcribing all of the audio"
                );
            })
            .ok(),
        None => None,
    };
    let transcribed = tokio::task::spawn_blocking(move || {
        transcribe_blocking(pieces, model, detector.as_deref())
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
    model: LocalModelId,
    detector: Option<&Path>,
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
    let models = model_dir();
    let cancel = CancelToken::new();
    let mut progress = |_| {};
    let mut segments = Vec::new();
    for Speech {
        mut samples,
        offset,
    } in pieces
    {
        let speech = detector.as_mut().and_then(|detector| {
            detector
                .speech(&samples)
                .inspect_err(|err| {
                    tracing::warn!(
                        ?err,
                        "speech detection failed; transcribing all of the piece"
                    );
                })
                .ok()
        });
        prepare(&mut samples, speech.as_deref());
        // The engine skips audio shorter than 300 ms, so a short piece gets silence after it.
        let shortest = usize::try_from(SAMPLE_RATE / 2).unwrap_or(usize::MAX);
        if samples.len() < shortest {
            samples.resize(shortest, 0.0);
        }
        let transcribe = |progress: &mut dyn FnMut(f64)| {
            clipy_local_stt::transcribe_local(&samples, model, models.as_deref(), progress, &cancel)
        };
        let transcript = match transcribe(&mut progress) {
            Err(SttError::ModelNotInstalled { .. }) => {
                tracing::info!(
                    model = model.as_str(),
                    "downloading the built-in speech model once"
                );
                clipy_local_stt::download_model(model, models.as_deref(), &mut progress, &cancel)?;
                transcribe(&mut progress)?
            }
            transcribed => transcribed?,
        };
        // The engine reports the stretches it failed on as gaps, and a transcript missing
        // some of the speech is no transcript.
        eyre::ensure!(
            transcript.gaps.is_empty(),
            "it could not transcribe {} stretches of the speech",
            transcript.gaps.len()
        );
        segments.extend(transcript.segments.into_iter().map(|segment| Segment {
            start: offset + Duration::from_millis(segment.start_ms),
            end: offset + Duration::from_millis(segment.end_ms),
            text: segment.text,
        }));
    }
    Ok(Transcript {
        engine: format!("built-in whisper.cpp ({})", model.as_str()),
        segments,
    })
}

/// Mutes everything in `samples` that is not speech and brings each stretch of speech to the
/// level of normal speech, so the engine's silence gate skips only what was muted.
///
/// Without speech detection, or when it finds none, all of the piece counts as speech, so a
/// stretch Silero misses still reaches Whisper.
fn prepare(samples: &mut [f32], speech: Option<&[Range<usize>]>) {
    let Some(stretches) = speech.filter(|stretches| !stretches.is_empty()) else {
        loudness::normalize(samples);
        return;
    };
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

/// Where downloaded models are kept: screenyap's cache, or Clipy's default without one.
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
        prepare(&mut samples, Some(&[quiet, loud]));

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

    /// When Silero finds no speech, nothing is muted: all of the piece is raised and reaches
    /// Whisper, so a reply Silero missed is not lost.
    #[test]
    fn a_piece_without_detected_speech_is_kept_whole() {
        let mut samples = vec![0.004; 10];
        prepare(&mut samples, Some(&[]));
        assert!(samples.iter().all(|sample| *sample > 0.1), "{samples:?}");
    }
}
