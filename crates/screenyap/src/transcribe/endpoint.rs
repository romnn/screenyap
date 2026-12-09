//! An OpenAI-compatible transcription endpoint, such as the Airtype desktop app's.

use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use reqwest::multipart::{Form, Part};

use super::audio::{SAMPLE_RATE, Speech, wav};
use super::{Hints, Segment};

/// The longest audio sent in one request.
///
/// Thirty minutes of 16 kHz 16-bit mono WAV is about 58 MB, safely under the 100 MB request
/// limit Airtype enforces.
const CHUNK: Duration = Duration::from_mins(30);

/// How long connecting may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long one transcription may take once the upload was accepted.
const RESPONSE_TIMEOUT: Duration = Duration::from_mins(20);

/// A configured endpoint.
#[derive(Clone, Debug)]
pub struct Endpoint {
    base_url: String,
    model: String,
    api_key: Option<String>,
    http: reqwest::Client,
}

/// The endpoint did not transcribe the audio.
#[derive(Debug, thiserror::Error)]
pub enum EndpointError {
    #[error("the transcription request to {url} failed")]
    Request {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("the transcription endpoint {url} answered {status}: {body}")]
    Status {
        url: String,
        status: reqwest::StatusCode,
        body: String,
    },
    #[error("the transcription endpoint {url} answered with an unexpected body")]
    Parse {
        url: String,
        #[source]
        source: serde_json::Error,
    },
    /// The endpoint gave text without segment timestamps, which the moments cannot be aligned
    /// with.
    #[error("the transcription endpoint {url} answered without segment timestamps")]
    NoTimestamps { url: String },
}

impl EndpointError {
    /// Whether the endpoint took the whole response timeout without answering.
    ///
    /// A connection that timed out is not one: nothing was sent, and a retry may get through.
    #[must_use]
    pub fn is_unanswered(&self) -> bool {
        matches!(self, Self::Request { source, .. } if source.is_timeout() && !source.is_connect())
    }
}

/// The `verbose_json` response.
#[derive(serde::Deserialize)]
struct Verbose {
    text: String,
    segments: Option<Vec<SegmentJson>>,
}

#[derive(serde::Deserialize)]
struct SegmentJson {
    start: f64,
    end: f64,
    text: String,
}

impl Endpoint {
    /// An endpoint at `base_url`, the API root ending in `/v1`.
    ///
    /// # Errors
    ///
    /// Returns an error when `base_url` is not an HTTP URL with a host, or the HTTP client
    /// cannot be built.
    pub fn new(base_url: &str, model: &str, api_key: Option<String>) -> eyre::Result<Self> {
        let url = reqwest::Url::parse(base_url)
            .wrap_err_with(|| format!("the transcription endpoint {base_url:?} is not a URL"))?;
        eyre::ensure!(
            matches!(url.scheme(), "http" | "https"),
            "the transcription endpoint {base_url:?} is not an http or https URL"
        );
        eyre::ensure!(
            url.has_host(),
            "the transcription endpoint {base_url:?} names no host"
        );
        // The recording's audio goes only to the configured address: a redirect or a proxy
        // would send it somewhere nobody configured.
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(RESPONSE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            model: model.to_owned(),
            api_key,
            http,
        })
    }

    /// Names the engine in the document, such as `whisper-1 at http://127.0.0.1:28282/v1`.
    #[must_use]
    pub fn describe(&self) -> String {
        format!("{} at {}", self.model, self.base_url)
    }

    /// Transcribes `speech` in chunks, asked with `hints`, and returns its segments on the
    /// video's timeline.
    ///
    /// # Errors
    ///
    /// Returns an [`EndpointError`] when the endpoint did not transcribe.
    pub async fn transcribe(
        &self,
        speech: &Speech,
        hints: &Hints,
    ) -> Result<Vec<Segment>, EndpointError> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "thirty minutes of samples fit usize on every supported platform"
        )]
        let chunk_samples = (CHUNK.as_secs() * u64::from(SAMPLE_RATE)) as usize;
        let mut segments = Vec::new();
        for (index, chunk) in speech.samples.chunks(chunk_samples.max(1)).enumerate() {
            let offset = speech.offset + Speech::duration_of(index * chunk_samples);
            let response = self.request(chunk, hints).await?;
            match response.segments.filter(|found| !found.is_empty()) {
                Some(found) => segments.extend(found.into_iter().map(|segment| Segment {
                    start: offset + seconds(segment.start),
                    end: offset + seconds(segment.end),
                    text: segment.text,
                })),
                // Silence can come back without segments, but speech never may.
                None if response.text.trim().is_empty() => {}
                None => {
                    return Err(EndpointError::NoTimestamps {
                        url: format!("{}/audio/transcriptions", self.base_url),
                    });
                }
            }
        }
        Ok(segments)
    }

    async fn request(&self, samples: &[f32], hints: &Hints) -> Result<Verbose, EndpointError> {
        let url = format!("{}/audio/transcriptions", self.base_url);
        let file = Part::bytes(wav(samples))
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|source| EndpointError::Request {
                url: url.clone(),
                source,
            })?;
        let mut form = Form::new()
            .part("file", file)
            .text("model", self.model.clone())
            .text("response_format", "verbose_json")
            .text("timestamp_granularities[]", "segment");
        if let Some(language) = &hints.language {
            form = form.text("language", language.clone());
        }
        if let Some(prompt) = hints.prompt(hints.vocabulary.len()) {
            form = form.text("prompt", prompt);
        }
        let mut request = self.http.post(&url).multipart(form);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request
            .send()
            .await
            .map_err(|source| EndpointError::Request {
                url: url.clone(),
                source,
            })?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|source| EndpointError::Request {
                url: url.clone(),
                source,
            })?;
        if !status.is_success() {
            return Err(EndpointError::Status {
                url,
                status,
                body: body.chars().take(300).collect(),
            });
        }
        serde_json::from_str(&body).map_err(|source| EndpointError::Parse { url, source })
    }
}

/// A non-negative number of seconds from the response, or zero if it is not one.
fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;

    use super::*;

    /// Serves one connection on a free local port, answering with `response` once the client
    /// has sent something, and returns the port.
    fn serve_once(response: &'static [u8]) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut request = [0_u8; 4096];
                let _read = stream.read(&mut request);
                let _written = stream.write_all(response);
            }
        });
        port
    }

    fn silence() -> Vec<f32> {
        vec![0.0; 1600]
    }

    /// The configured language and vocabulary reach the endpoint as `language` and `prompt`.
    #[tokio::test]
    async fn the_hints_are_sent_with_the_audio() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert_ne!(
                    reader.read_line(&mut line).unwrap(),
                    0,
                    "the request ended early"
                );
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0_u8; length];
            reader.read_exact(&mut body).unwrap();
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"text\":\"\"}")
                .unwrap();
            String::from_utf8_lossy(&body).into_owned()
        });
        let hints = Hints {
            language: Some("en".to_owned()),
            vocabulary: vec!["Eckdaten".to_owned(), "Claude Code".to_owned()],
        };
        let endpoint =
            Endpoint::new(&format!("http://127.0.0.1:{port}/v1"), "whisper-1", None).unwrap();

        endpoint.request(&silence(), &hints).await.unwrap();

        let request = received.join().unwrap();
        assert!(
            request.contains("name=\"language\"\r\n\r\nen\r\n"),
            "{request}"
        );
        assert!(
            request.contains("name=\"prompt\"\r\n\r\nEckdaten, Claude Code.\r\n"),
            "{request}"
        );
    }

    #[test]
    fn only_http_endpoints_are_accepted() {
        assert!(Endpoint::new("ftp://localhost/v1", "whisper-1", None).is_err());
        assert!(Endpoint::new("https://localhost/v1", "whisper-1", None).is_ok());
    }

    #[tokio::test]
    async fn a_connection_closed_during_tls_is_a_failure() {
        // The server accepts and hangs up before the handshake ends.
        let port = serve_once(b"");
        let endpoint =
            Endpoint::new(&format!("https://127.0.0.1:{port}/v1"), "whisper-1", None).unwrap();
        let err = endpoint
            .request(&silence(), &Hints::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, EndpointError::Request { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn a_failed_tls_handshake_is_a_failure() {
        // Plain HTTP where TLS is expected.
        let port = serve_once(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        let endpoint =
            Endpoint::new(&format!("https://127.0.0.1:{port}/v1"), "whisper-1", None).unwrap();
        let err = endpoint
            .request(&silence(), &Hints::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, EndpointError::Request { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn a_redirect_is_reported_and_not_followed() {
        let port = serve_once(
            b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:9/v1\r\nContent-Length: 0\r\n\r\n",
        );
        let endpoint =
            Endpoint::new(&format!("http://127.0.0.1:{port}/v1"), "whisper-1", None).unwrap();
        let err = endpoint
            .request(&silence(), &Hints::default())
            .await
            .err()
            .unwrap();
        assert!(
            matches!(err, EndpointError::Status { status, .. } if status == reqwest::StatusCode::TEMPORARY_REDIRECT),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn text_without_segments_is_an_error_but_silence_is_not() {
        let speech = Speech {
            samples: silence(),
            offset: Duration::ZERO,
        };
        let port = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 22\r\n\r\n{\"text\":\"hello there\"}",
        );
        let endpoint =
            Endpoint::new(&format!("http://127.0.0.1:{port}/v1"), "whisper-1", None).unwrap();
        let err = endpoint
            .transcribe(&speech, &Hints::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, EndpointError::NoTimestamps { .. }), "{err:?}");

        let port = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 36\r\n\r\n{\"text\":\"hello there\",\"segments\":[]}",
        );
        let endpoint =
            Endpoint::new(&format!("http://127.0.0.1:{port}/v1"), "whisper-1", None).unwrap();
        let err = endpoint
            .transcribe(&speech, &Hints::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, EndpointError::NoTimestamps { .. }), "{err:?}");

        let port = serve_once(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"text\":\"\"}");
        let endpoint =
            Endpoint::new(&format!("http://127.0.0.1:{port}/v1"), "whisper-1", None).unwrap();
        assert_eq!(
            endpoint
                .transcribe(&speech, &Hints::default())
                .await
                .unwrap(),
            Vec::new()
        );
    }
}
