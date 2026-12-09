//! The stand-in for the built-in speech recognizer in a build without the `local-whisper`
//! feature: a recording the endpoint fails to transcribe gets no transcript.

use super::audio::Speech;
use super::{Hints, TranscriptOutcome};

pub fn transcribe(
    _pieces: Vec<Speech>,
    _model: &str,
    _hints: &Hints,
) -> impl Future<Output = TranscriptOutcome> {
    std::future::ready(TranscriptOutcome::Failed {
        reason: "this build of screenyap has no built-in speech recognizer".to_owned(),
    })
}
