//! The microphone track of a finished recording, as 16 kHz mono samples.

use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::time::Duration;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

/// The sample rate speech recognizers expect.
pub const SAMPLE_RATE: u32 = 16_000;

/// Mono speech audio at [`SAMPLE_RATE`].
#[derive(Clone, Debug, Default)]
pub struct Speech {
    pub samples: Vec<f32>,
    /// The video position of the first sample.
    pub offset: Duration,
}

impl Speech {
    /// The duration of `count` samples.
    #[must_use]
    pub fn duration_of(count: usize) -> Duration {
        let micros = u64::try_from(count)
            .unwrap_or(u64::MAX)
            .saturating_mul(1_000_000)
            / u64::from(SAMPLE_RATE);
        Duration::from_micros(micros)
    }
}

/// The recording's audio could not be read.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("failed to open {path}")]
    Open {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read the audio of {path}")]
    Decode {
        path: PathBuf,
        #[source]
        source: SymphoniaError,
    },
    #[error("{path} has no audio track")]
    NoAudio { path: PathBuf },
}

/// Decodes the first audio track of `video` into 16 kHz mono, in pieces split where the capture
/// lost audio, each at its own place in the video.
///
/// # Errors
///
/// Returns [`AudioError`] when the file cannot be read or has no decodable audio track.
pub fn decode(video: &Path) -> Result<Vec<Speech>, AudioError> {
    let decode_error = |source| AudioError::Decode {
        path: video.to_owned(),
        source,
    };
    let file = std::fs::File::open(video).map_err(|source| AudioError::Open {
        path: video.to_owned(),
        source,
    })?;
    let stream = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    hint.with_extension("mp4");
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(decode_error)?;
    let no_audio = || AudioError::NoAudio {
        path: video.to_owned(),
    };
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(no_audio)?;
    let track_id = track.id;
    let time_base = track.time_base;
    let parameters = track
        .codec_params
        .as_ref()
        .and_then(|parameters| parameters.audio())
        .ok_or_else(no_audio)?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(parameters, &AudioDecoderOptions::default())
        .map_err(decode_error)?;

    let mut pieces: Vec<Piece> = Vec::new();
    let mut rate = None;
    let mut interleaved: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            // A file cut off while it was written still holds the speech before the cut.
            Err(err) if !pieces.is_empty() => {
                tracing::warn!(?err, "the audio ends early; keeping what came before");
                break;
            }
            Err(err) => return Err(decode_error(err)),
        };
        if packet.track_id != track_id {
            continue;
        }
        let start = time_base
            .and_then(|base| base.calc_time(packet.pts))
            .map(|time| Duration::from_secs_f64(time.as_secs_f64().max(0.0)));
        let block = match decoder.decode(&packet) {
            Ok(block) => block,
            // A corrupt packet loses a few milliseconds of audio, not the transcript.
            Err(SymphoniaError::DecodeError(err)) => {
                tracing::debug!(err, "skipped an undecodable audio packet");
                continue;
            }
            Err(err) => return Err(decode_error(err)),
        };
        let channels = block.spec().channels().count().max(1);
        let rate = *rate.get_or_insert(block.spec().rate());
        block.copy_to_vec_interleaved(&mut interleaved);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a channel count is tiny, far below f32's exact integer range"
        )]
        let scale = 1.0 / channels as f32;
        if let Some(samples) = piece_at(&mut pieces, start, rate) {
            samples.extend(
                interleaved
                    .chunks_exact(channels)
                    .map(|frame| frame.iter().sum::<f32>() * scale),
            );
        }
    }
    let rate = rate.ok_or_else(no_audio)?;
    Ok(pieces
        .into_iter()
        .map(|Piece { offset, samples }| Speech {
            samples: resample(&samples, rate),
            offset,
        })
        .collect())
}

/// Audio that starts this much after the previous audio ends was lost in between, and starts a
/// new piece; less is rounding.
const GAP: Duration = Duration::from_millis(50);

/// Mono audio at the track's own rate, from `offset` in the video on.
struct Piece {
    offset: Duration,
    samples: Vec<f32>,
}

/// The samples of the piece that a block starting at `start` belongs to, a new one when the
/// capture lost audio before it, so that speech after a gap keeps its place in the video.
fn piece_at(pieces: &mut Vec<Piece>, start: Option<Duration>, rate: u32) -> Option<&mut Vec<f32>> {
    let continues = |piece: &Piece| {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a sample count stays far below 2^52"
        )]
        let length = Duration::from_secs_f64(piece.samples.len() as f64 / f64::from(rate));
        start.is_none_or(|start| start <= piece.offset + length + GAP)
    };
    if !pieces.last().is_some_and(continues) {
        pieces.push(Piece {
            offset: start.unwrap_or_default(),
            samples: Vec::new(),
        });
    }
    pieces.last_mut().map(|piece| &mut piece.samples)
}

/// Resamples mono audio from `rate` to [`SAMPLE_RATE`].
///
/// A windowed-sinc low-pass removes what the lower rate cannot hold, then linear interpolation
/// picks the new samples; that is plenty for speech recognition.
#[must_use]
pub fn resample(samples: &[f32], rate: u32) -> Vec<f32> {
    if rate == SAMPLE_RATE || samples.is_empty() {
        return samples.to_vec();
    }
    let filtered = if rate > SAMPLE_RATE {
        low_pass(samples, f64::from(SAMPLE_RATE) * 0.45 / f64::from(rate))
    } else {
        samples.to_vec()
    };
    let step = f64::from(rate) / f64::from(SAMPLE_RATE);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "sample counts stay far below 2^52 and the result is non-negative"
    )]
    let count = (filtered.len() as f64 / step).floor() as usize;
    (0..count)
        .map(|index| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "sample indices stay far below 2^52"
            )]
            let position = index as f64 * step;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the position is non-negative and within the sample count"
            )]
            let before = position.floor() as usize;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the fraction is between 0 and 1"
            )]
            let fraction = (position - position.floor()) as f32;
            let first = filtered.get(before).copied().unwrap_or_default();
            let second = filtered.get(before + 1).copied().unwrap_or(first);
            first + (second - first) * fraction
        })
        .collect()
}

/// Filters out frequencies above `cutoff`, given as a fraction of the sample rate.
fn low_pass(samples: &[f32], cutoff: f64) -> Vec<f32> {
    const HALF_TAPS: usize = 32;
    let taps: Vec<f32> = (0..=2 * HALF_TAPS)
        .map(|index| {
            #[expect(clippy::cast_precision_loss, reason = "tap indices are tiny")]
            let n = index as f64 - HALF_TAPS as f64;
            let sinc = if n == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * PI * cutoff * n).sin() / (PI * n)
            };
            #[expect(clippy::cast_precision_loss, reason = "tap indices are tiny")]
            let window = 0.5 - 0.5 * (2.0 * PI * index as f64 / (2 * HALF_TAPS) as f64).cos();
            #[expect(clippy::cast_possible_truncation, reason = "a filter tap fits f32")]
            let tap = (sinc * window) as f32;
            tap
        })
        .collect();
    let sum: f32 = taps.iter().sum();
    (0..samples.len())
        .map(|index| {
            taps.iter()
                .enumerate()
                .filter_map(|(tap_index, tap)| {
                    let source = (index + tap_index).checked_sub(HALF_TAPS)?;
                    samples.get(source).map(|sample| sample * tap)
                })
                .sum::<f32>()
                / sum
        })
        .collect()
}

/// Encodes samples as a 16-bit PCM WAV file at [`SAMPLE_RATE`].
#[must_use]
pub fn wav(samples: &[f32]) -> Vec<u8> {
    let data_len = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    // PCM, one channel.
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the clamped sample scaled by i16::MAX fits i16"
        )]
        let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frequency: f64, rate: u32, seconds: f64) -> Vec<f32> {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "test sizes are small"
        )]
        let count = (f64::from(rate) * seconds) as usize;
        (0..count)
            .map(|index| {
                #[expect(clippy::cast_precision_loss, reason = "test indices are small")]
                let time = index as f64 / f64::from(rate);
                #[expect(clippy::cast_possible_truncation, reason = "a sample fits f32")]
                let sample = (2.0 * PI * frequency * time).sin() as f32;
                sample
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        #[expect(clippy::cast_precision_loss, reason = "test sizes are small")]
        let count = samples.len() as f32;
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / count).sqrt()
    }

    #[test]
    fn resampling_keeps_speech_and_drops_what_16_khz_cannot_hold() {
        // A 1 kHz tone, well inside the speech band, keeps its level.
        let speech = resample(&tone(1000.0, 48_000, 1.0), 48_000);
        assert_eq!(speech.len(), 16_000);
        assert!((rms(&speech[1000..15_000]) - 0.707).abs() < 0.05);

        // A 12 kHz tone would alias at 16 kHz, so the low-pass removes it.
        let hiss = resample(&tone(12_000.0, 48_000, 1.0), 48_000);
        assert!(rms(&hiss[1000..15_000]) < 0.05);
    }

    #[test]
    fn audio_after_a_gap_starts_a_new_piece_at_its_time() {
        let mut pieces = Vec::new();
        let add = |pieces: &mut Vec<Piece>, start| {
            if let Some(samples) = piece_at(pieces, Some(start), 1000) {
                samples.extend([1.0; 1000]);
            }
        };
        add(&mut pieces, Duration::ZERO);
        // A block right after the last one, or a little early from rounding, continues it.
        add(&mut pieces, Duration::from_secs(1));
        add(&mut pieces, Duration::from_millis(1990));
        assert_eq!(pieces.len(), 1);
        // A block ten minutes later starts a piece there, with nothing filled in between.
        add(&mut pieces, Duration::from_mins(10));
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].samples.len(), 3000);
        assert_eq!(pieces[1].offset, Duration::from_mins(10));
        assert_eq!(pieces[1].samples.len(), 1000);
    }

    #[test]
    fn writes_a_canonical_wav_header() {
        let bytes = wav(&[0.0, 1.0, -1.0]);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            16_000
        );
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 6);
        assert_eq!(i16::from_le_bytes([bytes[46], bytes[47]]), i16::MAX);
        assert_eq!(bytes.len(), 44 + 6);
    }
}
