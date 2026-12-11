//! The built-in speech recognizer, used when the endpoint keeps failing, and the speech
//! detection both engines rely on.
//!
//! It runs Whisper small through whisper.cpp, downloaded once with a pinned checksum, and finds
//! the speech with Silero on the same whisper.cpp.

mod download;
mod speech;
mod whisper;

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::Once;

use color_eyre::eyre;

use super::audio::Speech;
use super::heard::{Detected, Slice};
use super::{Hints, Segment, Transcript, TranscriptOutcome};
use whisper::Whisper;

/// Each of `pieces` with the stretches of speech Silero finds in it.
///
/// # Errors
///
/// Returns an error when the detection's thread stopped unexpectedly, which takes the pieces
/// with it.
pub async fn find_speech(pieces: Vec<Speech>) -> eyre::Result<Vec<Detected>> {
    let Some(models) = model_dir() else {
        tracing::warn!("no cache folder for the speech detection model; hearing all of the audio");
        return Ok(pieces
            .into_iter()
            .map(|piece| Detected {
                piece,
                speech: None,
            })
            .collect());
    };
    let model = download::fetch(&models, &speech::MODEL)
        .await
        .inspect_err(|err| {
            tracing::warn!(?err, "no speech detection model; hearing all of the audio");
        })
        .ok();
    tokio::task::spawn_blocking(move || {
        route_whisper_log();
        let mut detector = model.and_then(|path| {
            speech::Detector::load(&path)
                .inspect_err(|err| {
                    tracing::warn!(
                        ?err,
                        "speech detection failed to load; hearing all of the audio"
                    );
                })
                .ok()
        });
        pieces
            .into_iter()
            .map(|piece| {
                let speech = detector.as_mut().and_then(|detector| {
                    detector
                        .speech(&piece.samples)
                        .inspect_err(|err| {
                            tracing::warn!(
                                ?err,
                                "speech detection failed; hearing all of the piece"
                            );
                        })
                        .ok()
                });
                Detected { piece, speech }
            })
            .collect()
    })
    .await
    .map_err(|err| eyre::eyre!("speech detection stopped unexpectedly: {err}"))
}

/// Transcribes `slices` on this machine with the configured model and `hints`.
pub async fn transcribe(slices: Vec<Slice>, model: &str, hints: &Hints) -> TranscriptOutcome {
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
    let hints = hints.clone();
    let transcribed =
        tokio::task::spawn_blocking(move || transcribe_blocking(&slices, &whisper_model, &hints))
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

fn transcribe_blocking(slices: &[Slice], model: &Path, hints: &Hints) -> eyre::Result<Transcript> {
    route_whisper_log();
    let whisper = Whisper::load(model, hints)?;
    let mut segments = Vec::new();
    for slice in slices {
        let speech = slice.speech();
        segments.extend(
            whisper
                .decode(&speech.samples)?
                .into_iter()
                .map(|heard| Segment {
                    start: speech.offset + heard.start,
                    end: speech.offset + heard.end,
                    text: heard.text,
                }),
        );
    }
    Ok(Transcript {
        engine: format!("built-in whisper.cpp ({})", whisper::MODEL_NAME),
        segments,
    })
}

/// Sends whisper.cpp's log, a line for each stretch of speech it finds among others, to
/// screenyap's log instead of the daemon's standard error.
fn route_whisper_log() {
    static ROUTED: Once = Once::new();
    ROUTED.call_once(|| {
        #[expect(
            unsafe_code,
            reason = "setting whisper.cpp's log callback is an FFI call"
        )]
        // SAFETY: `log` is a valid callback for the life of the process and reads no user data.
        unsafe {
            whisper_rs_sys::whisper_log_set(Some(log), std::ptr::null_mut());
        }
    });
}

/// whisper.cpp's log callback: its errors are warnings in screenyap's log, everything else is
/// traced.
#[expect(
    unsafe_code,
    reason = "a C callback reads the C string whisper.cpp passes it"
)]
unsafe extern "C" fn log(
    level: whisper_rs_sys::ggml_log_level,
    text: *const c_char,
    _user_data: *mut c_void,
) {
    if text.is_null() {
        return;
    }
    // SAFETY: whisper.cpp passes a nul-terminated string that lives for the call.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    let text = text.trim_end();
    if level == whisper_rs_sys::ggml_log_level_GGML_LOG_LEVEL_ERROR {
        tracing::warn!(target: "whisper.cpp", "{text}");
    } else {
        tracing::trace!(target: "whisper.cpp", "{text}");
    }
}

/// Where downloaded models are kept, in screenyap's cache.
fn model_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join("screenyap").join("models"))
}
