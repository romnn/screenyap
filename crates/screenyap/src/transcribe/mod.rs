//! Speech to text for a finished recording.
//!
//! The configured endpoint transcribes first; the built-in engine runs only when the endpoint
//! cannot be reached at all, so a busy or failing endpoint never starts a second inference
//! outside its own scheduler.

mod audio;
mod endpoint;

cfg_select! {
    feature = "local-whisper" => {
        mod local;
    }
    _ => {
        mod local_disabled;
        use local_disabled as local;
    }
}

use std::path::Path;
use std::time::{Duration, Instant};

use color_eyre::eyre;

use crate::config::TranscriptionConfig;
use audio::Speech;
use endpoint::Endpoint;

/// How transcription ended.
#[derive(Clone, Debug)]
pub enum TranscriptOutcome {
    Transcribed(Transcript),
    Failed { reason: String },
}

/// A timestamped transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    /// The engine that produced it, such as `whisper-1 at http://127.0.0.1:28282/v1`.
    pub engine: String,
    pub segments: Vec<Segment>,
}

/// One stretch of speech.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
}

/// Transcribes recordings as the configuration says.
#[derive(Debug)]
pub struct Transcriber {
    endpoint: Endpoint,
    local_model: String,
}

impl Transcriber {
    /// Builds the transcriber; `api_key` is the value of the configured key variable, if set.
    ///
    /// # Errors
    ///
    /// Returns an error when no endpoint is configured or the HTTP client cannot be built.
    pub fn new(config: &TranscriptionConfig, api_key: Option<String>) -> eyre::Result<Self> {
        eyre::ensure!(
            !config.endpoint.trim().is_empty(),
            "transcription.endpoint is empty; it needs the base URL of an OpenAI-compatible API"
        );
        Ok(Self {
            endpoint: Endpoint::new(&config.endpoint, &config.model, api_key)?,
            local_model: config.local_model.clone(),
        })
    }

    /// Transcribes the microphone track of `video`, and logs which engine did it and how it went.
    pub async fn transcribe(&self, video: &Path) -> TranscriptOutcome {
        let started = Instant::now();
        let outcome = self.transcribe_untimed(video).await;
        let took = started.elapsed();
        match &outcome {
            TranscriptOutcome::Transcribed(transcript) => tracing::info!(
                engine = transcript.engine,
                segments = transcript.segments.len(),
                ?took,
                "transcribed the recording"
            ),
            TranscriptOutcome::Failed { reason } => {
                tracing::warn!(reason, ?took, "transcription failed");
            }
        }
        outcome
    }

    async fn transcribe_untimed(&self, video: &Path) -> TranscriptOutcome {
        let decoded = tokio::task::spawn_blocking({
            let video = video.to_owned();
            move || audio::decode(&video)
        })
        .await;
        let pieces = match decoded {
            Ok(Ok(pieces)) => pieces,
            Ok(Err(err)) => return failed(&err),
            Err(err) => return failed(&err),
        };

        let speech_length: Duration = pieces
            .iter()
            .map(|piece| Speech::duration_of(piece.samples.len()))
            .sum();
        if !self.endpoint.is_reachable().await {
            tracing::info!(
                endpoint = %self.endpoint.describe(),
                "nothing answers at the transcription endpoint"
            );
            return local::transcribe(pieces, &self.local_model).await;
        }
        tracing::info!(
            endpoint = %self.endpoint.describe(),
            speech = ?speech_length,
            "transcribing at the endpoint"
        );
        let mut segments = Vec::new();
        for piece in &pieces {
            match self.endpoint.transcribe(piece).await {
                Ok(found) => segments.extend(found),
                Err(err) => return failed(&err),
            }
        }
        TranscriptOutcome::Transcribed(Transcript {
            engine: self.endpoint.describe(),
            segments,
        })
    }
}

/// A failed transcription, with the whole error chain as the reason.
fn failed(err: &(dyn std::error::Error + 'static)) -> TranscriptOutcome {
    let mut reason = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        reason.push_str(": ");
        reason.push_str(&cause.to_string());
        source = cause.source();
    }
    TranscriptOutcome::Failed { reason }
}
