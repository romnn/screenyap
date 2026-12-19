//! Speech to text for a finished recording.
//!
//! Both engines hear the same slices of speech ([`heard`]).
//! The configured endpoint transcribes first, asked again a few times when it fails.
//! When it never succeeds, the built-in engine transcribes instead, so one failed request does
//! not cost a take its transcript.

pub(crate) mod audio;
mod endpoint;
mod heard;
mod loudness;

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
use heard::Slice;

/// How long to wait before each further attempt at the endpoint; after the last, the
/// built-in engine takes over.
const RETRY_WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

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

/// What is known about the speech before it is heard, which both engines are given.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hints {
    /// The language spoken, as an ISO 639-1 code; detected when `None`.
    pub language: Option<String>,
    /// Terms the speech uses, which a recognizer is prompted with so it writes them as listed.
    pub vocabulary: Vec<String>,
}

impl Hints {
    /// The hints the configuration gives.
    ///
    /// # Errors
    ///
    /// Returns an error when the language is not a two-letter code.
    pub fn new(config: &TranscriptionConfig) -> eyre::Result<Self> {
        let language = config
            .language
            .as_deref()
            .map(str::trim)
            .filter(|language| !language.is_empty());
        if let Some(language) = language {
            eyre::ensure!(
                language.len() == 2 && language.chars().all(|letter| letter.is_ascii_lowercase()),
                r#"transcription.language is {language:?}; it needs a two-letter code such as "en""#
            );
        }
        Ok(Self {
            language: language.map(str::to_owned),
            vocabulary: config
                .vocabulary
                .iter()
                .map(|term| term.trim())
                .filter(|term| !term.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }

    /// The prompt naming the first `terms` of the vocabulary, or `None` for none.
    #[must_use]
    pub fn prompt(&self, terms: usize) -> Option<String> {
        let terms = self.vocabulary.get(..terms).unwrap_or(&self.vocabulary);
        (!terms.is_empty()).then(|| format!("{}.", terms.join(", ")))
    }
}

/// Transcribes recordings as the configuration says.
#[derive(Debug)]
pub struct Transcriber {
    endpoint: Endpoint,
    local_model: String,
    hints: Hints,
}

impl Transcriber {
    /// Builds the transcriber; `api_key` is the value of the configured key variable, if set.
    ///
    /// # Errors
    ///
    /// Returns an error when no endpoint is configured, the language is not a two-letter code,
    /// or the HTTP client cannot be built.
    pub fn new(config: &TranscriptionConfig, api_key: Option<String>) -> eyre::Result<Self> {
        eyre::ensure!(
            !config.endpoint.trim().is_empty(),
            "transcription.endpoint is empty; it needs the base URL of an OpenAI-compatible API"
        );
        let hints = Hints::new(config)?;
        Ok(Self {
            endpoint: Endpoint::new(&config.endpoint, &config.model, api_key)?,
            local_model: config.local_model.clone(),
            hints,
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
        let slices = match local::find_speech(pieces).await {
            Ok(detected) => heard::slices(detected),
            Err(err) => return failed(err.as_ref()),
        };

        let endpoint_failure = match self.at_endpoint(&slices).await {
            Ok(segments) => {
                return TranscriptOutcome::Transcribed(Transcript {
                    engine: self.endpoint.describe(),
                    segments,
                });
            }
            Err(reason) => reason,
        };
        tracing::warn!(
            reason = endpoint_failure,
            "the transcription endpoint failed; transcribing with the built-in engine"
        );
        match local::transcribe(slices, &self.local_model, &self.hints).await {
            TranscriptOutcome::Failed { reason } => TranscriptOutcome::Failed {
                reason: format!("{endpoint_failure}; then {reason}"),
            },
            transcribed @ TranscriptOutcome::Transcribed(_) => transcribed,
        }
    }

    /// Transcribes every slice at the endpoint, asking it again after each wait in
    /// [`RETRY_WAITS`], and returns the last failure.
    ///
    /// An attempt the endpoint left unanswered is not repeated: it already had the whole
    /// response timeout, and asking again would hold up the take's delivery as long once more.
    async fn at_endpoint(&self, slices: &[Slice]) -> Result<Vec<Segment>, String> {
        let speech_length: Duration = slices
            .iter()
            .map(|slice| Speech::duration_of(slice.speech().samples.len()))
            .sum();
        let mut waits = RETRY_WAITS.into_iter();
        loop {
            tracing::info!(
                endpoint = %self.endpoint.describe(),
                speech = ?speech_length,
                "transcribing at the endpoint"
            );
            let err = match self.all_slices_at_endpoint(slices).await {
                Ok(segments) => return Ok(segments),
                Err(err) => err,
            };
            let Some(wait) = waits.next().filter(|_| !err.is_unanswered()) else {
                return Err(reason(&err));
            };
            tracing::warn!(
                reason = reason(&err),
                ?wait,
                "the transcription endpoint failed; asking it again"
            );
            tokio::time::sleep(wait).await;
        }
    }

    async fn all_slices_at_endpoint(
        &self,
        slices: &[Slice],
    ) -> Result<Vec<Segment>, endpoint::EndpointError> {
        let mut segments = Vec::new();
        for slice in slices {
            segments.extend(self.endpoint.transcribe(slice, &self.hints).await?);
        }
        Ok(segments)
    }
}

/// A failed transcription, with the whole error chain as the reason.
fn failed(err: &(dyn std::error::Error + 'static)) -> TranscriptOutcome {
    TranscriptOutcome::Failed {
        reason: reason(err),
    }
}

/// The whole error chain of `err`, as one line.
fn reason(err: &(dyn std::error::Error + 'static)) -> String {
    let mut reason = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        reason.push_str(": ");
        reason.push_str(&cause.to_string());
        source = cause.source();
    }
    reason
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;

    use super::*;

    /// Serves one connection per response on a free local port, each answered once its whole
    /// request has arrived, and returns the port.
    fn serve(responses: Vec<String>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for response in responses {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        return;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                reader
                    .by_ref()
                    .take(length)
                    .read_to_end(&mut Vec::new())
                    .unwrap();
                reader.get_mut().write_all(response.as_bytes()).unwrap();
            }
        });
        port
    }

    /// The configuration's language and vocabulary become the hints, blank terms left out, and
    /// a language that is not a two-letter code is refused.
    #[test]
    fn the_hints_come_from_the_configuration() {
        let config = TranscriptionConfig {
            language: Some(" en ".to_owned()),
            vocabulary: vec![
                "Eckdaten".to_owned(),
                " ".to_owned(),
                "Claude Code".to_owned(),
            ],
            ..TranscriptionConfig::default()
        };
        let hints = Hints::new(&config).unwrap();
        assert_eq!(hints.language.as_deref(), Some("en"));
        assert_eq!(hints.prompt(2).as_deref(), Some("Eckdaten, Claude Code."));
        assert_eq!(hints.prompt(1).as_deref(), Some("Eckdaten."));

        let config = TranscriptionConfig {
            language: Some("en-US".to_owned()),
            ..TranscriptionConfig::default()
        };
        assert!(Hints::new(&config).is_err());
        assert_eq!(Hints::default().prompt(0), None);
    }

    /// An attempt that fails after an earlier slice was transcribed sends every slice again,
    /// and only the new attempt's segments are kept, each at its slice's time.
    #[tokio::test]
    async fn a_failing_endpoint_is_asked_again() {
        let ok = |text: &str| {
            let body = format!(
                r#"{{"text":"{text}","segments":[{{"start":0.02,"end":0.08,"text":"{text}"}}]}}"#
            );
            format!(
                // HTTP ends its lines with CRLF, which indoc cannot write.
                // ast-grep-ignore: rust-multiline-string-needs-indoc
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        let port = serve(vec![
            ok("lost"),
            // HTTP ends its lines with CRLF, which indoc cannot write.
            // ast-grep-ignore: rust-multiline-string-needs-indoc
            "HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                .to_owned(),
            ok("first"),
            ok("second"),
        ]);
        let transcriber = Transcriber {
            endpoint: Endpoint::new(&format!("http://127.0.0.1:{port}/v1"), "whisper-1", None)
                .unwrap(),
            local_model: String::new(),
            hints: Hints::default(),
        };
        // Two pieces on either side of a gap in the capture's audio.
        let piece = |offset| heard::Detected {
            piece: Speech {
                samples: vec![0.0; 1600],
                offset: Duration::from_secs(offset),
            },
            speech: None,
        };

        let segments = transcriber
            .at_endpoint(&heard::slices(vec![piece(10), piece(40)]))
            .await
            .unwrap();

        let segment = |at: u64, text: &str| Segment {
            start: Duration::from_millis(at + 20),
            end: Duration::from_millis(at + 80),
            text: text.to_owned(),
        };
        assert_eq!(
            segments,
            [segment(10_000, "first"), segment(40_000, "second")]
        );
    }
}
