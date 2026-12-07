//! The built-in speech recognizer, used when the endpoint keeps failing.
//!
//! It runs whisper.cpp through Clipy's `clipy-local-stt`, which downloads the model once with a
//! pinned checksum.

use std::path::PathBuf;
use std::time::Duration;

use clipy_local_stt::{CancelToken, LocalModelId, SttError};
use color_eyre::eyre;

use super::audio::{SAMPLE_RATE, Speech};
use super::{Segment, Transcript, TranscriptOutcome};

/// The level the engine gets the loudest speech at, about -10 dBFS.
///
/// The engine takes every 0.4 s in which no sample reaches -30 dBFS for silence and skips it,
/// and a quiet microphone records whole takes under that.
const LOUD: f32 = 0.3;

/// Transcribes `speech` on this machine with the configured model.
pub async fn transcribe(mut pieces: Vec<Speech>, model: &str) -> TranscriptOutcome {
    let Some(model) = LocalModelId::parse(model) else {
        return TranscriptOutcome::Failed {
            reason: format!("{model:?} is not a built-in model"),
        };
    };
    tracing::info!(?model, "transcribing with the built-in engine");
    raise(&mut pieces);
    let transcribed =
        tokio::task::spawn_blocking(move || transcribe_blocking(&pieces, model)).await;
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

fn transcribe_blocking(pieces: &[Speech], model: LocalModelId) -> eyre::Result<Transcript> {
    let models = model_dir();
    let cancel = CancelToken::new();
    let mut progress = |_| {};
    let mut segments = Vec::new();
    for speech in pieces {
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

/// Raises quiet audio so its loudest speech reaches [`LOUD`], so the engine hears it.
///
/// The level of the loudest speech is the one a thousandth of the samples above -60 dBFS
/// exceed, so a click does not set it, and silence, however long, does not lower it; louder
/// samples are clipped.
/// A take with no sample over -60 dBFS there is left as it is.
fn raise(pieces: &mut [Speech]) {
    // A histogram of levels in steps of 1/1000 of full scale, the lowest step being silence.
    let mut counts = [0_usize; 1001];
    for sample in pieces.iter().flat_map(|piece| &piece.samples) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the level is clamped to 0..=1000 first"
        )]
        let step = (sample.abs().min(1.0) * 1000.0) as usize;
        if let Some(count) = counts.get_mut(step) {
            *count += 1;
        }
    }
    let louder_allowed = counts.iter().skip(1).sum::<usize>() / 1000;
    let mut louder = 0;
    let Some((step, _)) = counts.iter().enumerate().skip(1).rev().find(|(_, count)| {
        louder += *count;
        louder > louder_allowed
    }) else {
        return;
    };
    #[expect(clippy::cast_precision_loss, reason = "the step is at most 1000")]
    let loudest_speech = step as f32 / 1000.0;
    if loudest_speech >= LOUD {
        return;
    }
    let gain = LOUD / loudest_speech;
    for sample in pieces.iter_mut().flat_map(|piece| &mut piece.samples) {
        *sample = (*sample * gain).clamp(-1.0, 1.0);
    }
}

/// Where downloaded models are kept: screenyap's cache, or Clipy's default without one.
fn model_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join("screenyap").join("models"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(samples: Vec<f32>) -> Speech {
        Speech {
            samples,
            offset: Duration::ZERO,
        }
    }

    /// Quiet speech is raised to [`LOUD`] across all pieces alike, and a click louder than
    /// the speech neither sets the level nor stays unclipped.
    #[test]
    fn quiet_speech_is_raised_past_a_click() {
        let mut speech: Vec<f32> = (0..4000)
            .map(|index| if index % 2 == 0 { 0.02 } else { -0.01 })
            .collect();
        speech[100] = 0.5;
        let mut pieces = [piece(speech), piece(vec![0.005; 1000])];
        raise(&mut pieces);
        assert!((pieces[0].samples[0] - LOUD).abs() < 1e-6);
        assert!((pieces[0].samples[1] + LOUD / 2.0).abs() < 1e-6);
        assert!((pieces[0].samples[100] - 1.0).abs() < f32::EPSILON);
        assert!((pieces[1].samples[0] - LOUD / 4.0).abs() < 1e-6);
    }

    /// A short phrase in a long silence is raised, since silence does not count toward the
    /// samples allowed above the level.
    #[test]
    fn a_short_phrase_in_long_silence_is_raised() {
        let mut samples = vec![0.0; 1_000_000];
        samples.extend([0.03; 100]);
        let mut pieces = [piece(samples)];
        raise(&mut pieces);
        assert!((pieces[0].samples[1_000_000] - LOUD).abs() < 1e-6);
    }

    /// A take under -60 dBFS throughout, and a loud one, are left as they are.
    #[test]
    fn silence_and_loud_audio_are_left_alone() {
        let mut silent = [piece(vec![0.000_5; 100])];
        raise(&mut silent);
        assert_eq!(silent[0].samples, [0.000_5; 100]);

        let mut loud = [piece(vec![0.9, -0.5])];
        raise(&mut loud);
        assert_eq!(loud[0].samples, [0.9, -0.5]);
    }
}
