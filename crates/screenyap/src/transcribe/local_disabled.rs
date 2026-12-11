//! The stand-in for the built-in speech recognizer in a build without the `local-whisper`
//! feature: no speech detection, so the engines hear all of the audio, and a recording the
//! endpoint fails to transcribe gets no transcript.

use color_eyre::eyre;

use super::audio::Speech;
use super::heard::{Detected, Slice};
use super::{Hints, TranscriptOutcome};

/// Each of `pieces`, with no speech detection.
pub fn find_speech(pieces: Vec<Speech>) -> impl Future<Output = eyre::Result<Vec<Detected>>> {
    std::future::ready(Ok(pieces
        .into_iter()
        .map(|piece| Detected {
            piece,
            speech: None,
        })
        .collect()))
}

pub fn transcribe(
    _slices: Vec<Slice>,
    _model: &str,
    _hints: &Hints,
) -> impl Future<Output = TranscriptOutcome> {
    std::future::ready(TranscriptOutcome::Failed {
        reason: "this build of screenyap has no built-in speech recognizer".to_owned(),
    })
}
