//! Silero voice activity detection through the whisper.cpp that Clipy links.
//!
//! The built-in engine gets only the speech Silero finds, with everything else muted, so Whisper
//! does not invent text in a take's noise and the engine's own silence gate skips the rest.

use std::ffi::CString;
use std::ops::Range;
use std::os::raw::c_int;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use sha2::{Digest as _, Sha256};
use whisper_rs_sys as whisper;

/// Silero v6.2.0 as whisper.cpp loads it, from `ggml-org/whisper-vad` at a pinned commit.
const MODEL_URL: &str = "https://huggingface.co/ggml-org/whisper-vad/resolve/\
                         9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin";
const MODEL_FILE: &str = "ggml-silero-v6.2.0.bin";
const MODEL_SHA256: &str = "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987";

/// How long fetching the model may take; without it, the take is transcribed unmuted.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Samples whisper.cpp may add to the audio's length, rounding it to Silero's windows and
/// padding the speech it finds, which the length it is given must leave room for in a C `int`.
const HEADROOM: usize = 16_000;

/// Samples in one centisecond of 16 kHz audio, the unit whisper.cpp gives speech times in.
const SAMPLES_PER_CENTISECOND: f32 = 160.0;

/// The Silero model in `models`, downloaded and checked the first time it is needed.
///
/// # Errors
///
/// Returns an error when the model is missing and cannot be downloaded, or does not match its
/// checksum.
pub async fn model(models: &Path) -> eyre::Result<PathBuf> {
    let path = models.join(MODEL_FILE);
    if let Ok(bytes) = tokio::fs::read(&path).await {
        if checksum(&bytes) == MODEL_SHA256 {
            return Ok(path);
        }
        tracing::warn!(path = %path.display(), "the speech detection model is damaged");
    }
    tracing::info!("downloading the speech detection model once");
    let http = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()?;
    let bytes = http
        .get(MODEL_URL)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .wrap_err_with(|| format!("failed to download {MODEL_URL}"))?
        .bytes()
        .await
        .wrap_err_with(|| format!("failed to download {MODEL_URL}"))?;
    let digest = checksum(&bytes);
    eyre::ensure!(
        digest == MODEL_SHA256,
        "{MODEL_URL} has the checksum {digest}, not {MODEL_SHA256}"
    );
    // Written beside the model under a name of this process's own and renamed, so the model
    // file is always whole, even while another recovery downloads it too.
    tokio::fs::create_dir_all(models).await?;
    let partial = models.join(format!("{MODEL_FILE}.{}.partial", std::process::id()));
    tokio::fs::write(&partial, &bytes)
        .await
        .wrap_err_with(|| format!("failed to write {}", partial.display()))?;
    tokio::fs::rename(&partial, &path)
        .await
        .wrap_err_with(|| format!("failed to move the model to {}", path.display()))?;
    Ok(path)
}

/// The SHA-256 of `bytes`, in lowercase hex.
fn checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Silero on whisper.cpp's CPU backend.
pub struct Detector {
    context: NonNull<whisper::whisper_vad_context>,
}

impl Detector {
    /// Loads the Silero model at `path`.
    ///
    /// # Errors
    ///
    /// Returns an error when the path cannot be passed to whisper.cpp or it cannot load the
    /// model.
    #[expect(
        unsafe_code,
        reason = "loading the model is an FFI call into whisper.cpp"
    )]
    pub fn load(path: &Path) -> eyre::Result<Self> {
        let c_path = path
            .to_str()
            .and_then(|path| CString::new(path).ok())
            .ok_or_eyre("the speech detection model's path is not UTF-8 without nul bytes")?;
        // SAFETY: the default parameters take no input.
        let mut params = unsafe { whisper::whisper_vad_default_context_params() };
        params.use_gpu = false;
        // SAFETY: `c_path` is a nul-terminated string that outlives the call, which copies what
        // it needs; a null result means the model did not load.
        let context =
            unsafe { whisper::whisper_vad_init_from_file_with_params(c_path.as_ptr(), params) };
        let context = NonNull::new(context).ok_or_else(|| {
            eyre::eyre!(
                "whisper.cpp could not load the speech detection model {}",
                path.display()
            )
        })?;
        Ok(Self { context })
    }

    /// The stretches of speech in `samples`, as sample ranges, in order.
    ///
    /// # Errors
    ///
    /// Returns an error when the audio is too long to pass to whisper.cpp or detection fails.
    #[expect(
        unsafe_code,
        reason = "detecting speech is a series of FFI calls into whisper.cpp"
    )]
    pub fn speech(&mut self, samples: &[f32]) -> eyre::Result<Vec<Range<usize>>> {
        if samples.is_empty() {
            return Ok(Vec::new());
        }
        let count = c_int::try_from(samples.len())
            .ok()
            .filter(|_| c_int::try_from(samples.len() + HEADROOM).is_ok())
            .ok_or_eyre("the audio is too long for speech detection")?;
        // SAFETY: the default parameters take no input.
        let mut params = unsafe { whisper::whisper_vad_default_params() };
        // Generous, since what it misses is muted: a lower threshold than whisper.cpp's 0.5,
        // and a fifth of a second kept around each stretch.
        params.threshold = 0.35;
        params.min_speech_duration_ms = 100;
        params.speech_pad_ms = 200;
        // SAFETY: the context is live while `self` is, `samples` holds `count` floats for the
        // call's duration, and a null result means detection failed.
        let segments = unsafe {
            whisper::whisper_vad_segments_from_samples(
                self.context.as_ptr(),
                params,
                samples.as_ptr(),
                count,
            )
        };
        let segments = NonNull::new(segments).ok_or_eyre("whisper.cpp could not detect speech")?;
        // SAFETY: `segments` is the live result of the call above, and every index read is
        // below the count it reports; it is freed once, after the last read.
        let stretches = unsafe {
            let total = whisper::whisper_vad_segments_n_segments(segments.as_ptr());
            let stretches = (0..total)
                .map(|index| {
                    let start =
                        whisper::whisper_vad_segments_get_segment_t0(segments.as_ptr(), index);
                    let end =
                        whisper::whisper_vad_segments_get_segment_t1(segments.as_ptr(), index);
                    sample_at(start, samples.len())..sample_at(end, samples.len())
                })
                .collect();
            whisper::whisper_vad_free_segments(segments.as_ptr());
            stretches
        };
        Ok(stretches)
    }
}

impl Drop for Detector {
    #[expect(
        unsafe_code,
        reason = "freeing the context is an FFI call into whisper.cpp"
    )]
    fn drop(&mut self) {
        // SAFETY: the context came from `whisper_vad_init_from_file_with_params` and is freed
        // only here, once.
        unsafe { whisper::whisper_vad_free(self.context.as_ptr()) };
    }
}

/// The sample at `centiseconds`, within `0..=len`.
fn sample_at(centiseconds: f32, len: usize) -> usize {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the time is clamped to the audio, whose length fits usize"
    )]
    let sample = (centiseconds * SAMPLES_PER_CENTISECOND).max(0.0).round() as usize;
    sample.min(len)
}

/// Mutes everything in `samples` outside the stretches of `speech`, which are in order.
pub fn mute_all_but(samples: &mut [f32], speech: &[Range<usize>]) {
    let mut start = 0;
    for stretch in speech {
        if let Some(gap) = samples.get_mut(start..stretch.start.max(start)) {
            gap.fill(0.0);
        }
        start = start.max(stretch.end);
    }
    if let Some(rest) = samples.get_mut(start..) {
        rest.fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the samples inside the stretches of speech keep their value.
    #[test]
    fn everything_outside_the_speech_is_muted() {
        let mut samples = vec![1.0; 10];
        mute_all_but(&mut samples, &[1..3, 6..8]);
        assert_eq!(samples, [0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0]);
    }
}
