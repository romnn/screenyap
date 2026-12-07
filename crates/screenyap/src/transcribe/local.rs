//! The built-in speech recognizer, used when the endpoint keeps failing.
//!
//! It runs whisper.cpp through Clipy's `clipy-local-stt`, which downloads the model once with a
//! pinned checksum.

use std::path::PathBuf;
use std::time::Duration;

use clipy_local_stt::{CancelToken, LocalModelId, SttError};

use super::audio::{SAMPLE_RATE, Speech};
use super::{Segment, Transcript, TranscriptOutcome};

/// The peak the engine gets the audio at, about -3 dBFS.
///
/// The engine takes everything under -30 dBFS for silence and skips it, and a quiet microphone
/// records whole takes under that.
const PEAK: f32 = 0.7;

/// The most the audio is raised, 40 dB, so a take of near silence stays silent rather than
/// becoming loud noise the model hears words in.
const MAX_GAIN: f32 = 100.0;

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
            reason: format!("the built-in engine failed: {err}"),
        },
        Err(err) => TranscriptOutcome::Failed {
            reason: format!("the built-in engine stopped unexpectedly: {err}"),
        },
    }
}

fn transcribe_blocking(pieces: &[Speech], model: LocalModelId) -> Result<Transcript, SttError> {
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

/// Raises quiet audio to [`PEAK`], by at most [`MAX_GAIN`], so the engine hears it.
fn raise(pieces: &mut [Speech]) {
    let peak = pieces
        .iter()
        .flat_map(|piece| &piece.samples)
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    if peak == 0.0 || peak >= PEAK {
        return;
    }
    let gain = (PEAK / peak).min(MAX_GAIN);
    for sample in pieces.iter_mut().flat_map(|piece| &mut piece.samples) {
        *sample *= gain;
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

    /// A microphone that peaks under the engine's silence level is raised to [`PEAK`] across
    /// all pieces alike.
    #[test]
    fn quiet_audio_is_raised_to_the_peak() {
        let mut pieces = [piece(vec![0.02, -0.01]), piece(vec![0.007])];
        raise(&mut pieces);
        let samples: Vec<f32> = pieces
            .iter()
            .flat_map(|piece| piece.samples.clone())
            .collect();
        let expected = [0.7, -0.35, 0.245];
        for (sample, expected) in samples.iter().zip(expected) {
            assert!((sample - expected).abs() < 1e-6, "{samples:?}");
        }
    }

    /// Near silence is raised by at most [`MAX_GAIN`], and loud audio is left alone.
    #[test]
    fn near_silence_stays_quiet_and_loud_audio_is_untouched() {
        let mut quiet = [piece(vec![0.000_01])];
        raise(&mut quiet);
        assert!((quiet[0].samples[0] - 0.001).abs() < 1e-9);

        let mut loud = [piece(vec![0.9, -0.5])];
        raise(&mut loud);
        assert_eq!(loud[0].samples, [0.9, -0.5]);
    }
}
