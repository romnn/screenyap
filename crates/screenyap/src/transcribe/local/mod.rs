//! The built-in speech recognizer, used when the endpoint keeps failing.
//!
//! It runs whisper.cpp through Clipy's `clipy-local-stt`, which downloads the model once with a
//! pinned checksum.
//! Each piece of audio is first brought to the level of normal speech, and everything Silero
//! does not find speech in is muted.

mod loudness;
mod speech;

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
    mut pieces: Vec<Speech>,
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
    for speech in &mut pieces {
        prepare(&mut speech.samples, detector.as_mut());
        // The engine skips audio shorter than 300 ms, so a short piece gets silence after it.
        let mut samples = speech.samples.clone();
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
            start: speech.offset + Duration::from_millis(segment.start_ms),
            end: speech.offset + Duration::from_millis(segment.end_ms),
            text: segment.text,
        }));
    }
    Ok(Transcript {
        engine: format!("built-in whisper.cpp ({})", model.as_str()),
        segments,
    })
}

/// Mutes everything in `samples` that is not speech and brings the speech to the level of
/// normal speech; without speech detection, all of it counts as speech.
fn prepare(samples: &mut [f32], detector: Option<&mut speech::Detector>) {
    let everything = 0..samples.len();
    let stretches = match detector.map(|detector| detector.speech(samples)) {
        Some(Ok(stretches)) => {
            let kept: usize = stretches.iter().map(ExactSizeIterator::len).sum();
            tracing::debug!(
                stretches = stretches.len(),
                speech = ?Speech::duration_of(kept),
                of = ?Speech::duration_of(samples.len()),
                "detected speech"
            );
            speech::mute_all_but(samples, &stretches);
            stretches
        }
        Some(Err(err)) => {
            tracing::warn!(
                ?err,
                "speech detection failed; transcribing all of the piece"
            );
            vec![everything]
        }
        None => vec![everything],
    };
    loudness::normalize(samples, &stretches);
}

/// Where downloaded models are kept: screenyap's cache, or Clipy's default without one.
fn model_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join("screenyap").join("models"))
}
