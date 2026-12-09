//! Whisper through whisper.cpp: one loaded model that transcribes pieces of speech.

use std::borrow::Cow;
use std::ffi::{CStr, CString};
use std::os::raw::c_int;
use std::path::Path;
use std::ptr::NonNull;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use whisper_rs_sys as whisper;

use super::download::Pinned;
use crate::transcribe::Hints;
use crate::transcribe::audio::{SAMPLE_RATE, Speech};

/// The one model the built-in engine runs: Whisper small as ggml `q5_1`, at whisper.cpp's pinned
/// commit, in the folder screenyap kept it in before.
pub const MODEL: Pinned = Pinned {
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/\
          5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small-q5_1.bin",
    path: "whisper-small/ggml-small-q5_1.bin",
    sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    bytes: 190_085_487,
};

/// The name `transcription.local_model` gives [`MODEL`].
pub const MODEL_NAME: &str = "whisper-small";

/// The shortest audio whisper.cpp is given: it reads past the end of anything much shorter, and
/// skips it, so shorter audio gets silence after it.
const SHORTEST: usize = SAMPLE_RATE as usize / 2;

/// A loaded model, with what every piece of one take is decoded with.
pub struct Whisper {
    context: NonNull<whisper::whisper_context>,
    /// The language every piece is decoded in, or `None` to detect it in each.
    language: Option<CString>,
    /// The prompt as tokens, within the part of the text context whisper keeps for one.
    prompt: Vec<whisper::whisper_token>,
    threads: c_int,
}

/// One stretch of text, timed from the start of the piece it was heard in.
pub struct Heard {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
}

impl Whisper {
    /// Loads the model at `path`, to decode with `hints`.
    ///
    /// # Errors
    ///
    /// Returns an error when whisper.cpp cannot load the model or the hints cannot be passed to
    /// it.
    #[expect(
        unsafe_code,
        reason = "loading the model is an FFI call into whisper.cpp"
    )]
    pub fn load(path: &Path, hints: &Hints) -> eyre::Result<Self> {
        let c_path = path
            .to_str()
            .and_then(|path| CString::new(path).ok())
            .ok_or_eyre("the speech model's path is not UTF-8 without nul bytes")?;
        // SAFETY: the default parameters take no input; `c_path` is a nul-terminated string that
        // outlives the call, and a null result means the model did not load.
        let context = unsafe {
            let params = whisper::whisper_context_default_params();
            whisper::whisper_init_from_file_with_params(c_path.as_ptr(), params)
        };
        let context = NonNull::new(context).ok_or_else(|| {
            eyre::eyre!(
                "whisper.cpp could not load the speech model {}",
                path.display()
            )
        })?;
        let threads = std::thread::available_parallelism().map_or(4, |count| count.get().min(8));
        let mut whisper = Self {
            context,
            language: None,
            prompt: Vec::new(),
            threads: c_int::try_from(threads)?,
        };
        if let Some(language) = &hints.language {
            let language = CString::new(language.as_str())?;
            // SAFETY: `language` is a nul-terminated string that outlives the call.
            let known = unsafe { whisper::whisper_lang_id(language.as_ptr()) } >= 0;
            eyre::ensure!(known, "whisper.cpp does not know the language {language:?}");
            whisper.language = Some(language);
        }
        whisper.prompt = whisper.prompt_tokens(hints)?;
        Ok(whisper)
    }

    /// The vocabulary's prompt as tokens, its last terms dropped until it fits the half of the
    /// text context whisper keeps for a prompt with its marker token: whisper would drop the
    /// first ones, the terms listed first.
    #[expect(unsafe_code, reason = "tokenizing is an FFI call into whisper.cpp")]
    fn prompt_tokens(&self, hints: &Hints) -> eyre::Result<Vec<whisper::whisper_token>> {
        // SAFETY: the context is live while `self` is.
        let budget = unsafe { whisper::whisper_n_text_ctx(self.context.as_ptr()) } / 2 - 1;
        let budget = usize::try_from(budget)?;
        for terms in (1..=hints.vocabulary.len()).rev() {
            let Some(text) = hints.prompt(terms) else {
                break;
            };
            let c_text = CString::new(text.as_str())?;
            // Every token is at least one byte, so the text's length bounds its token count.
            let mut tokens = vec![0; text.len()];
            // SAFETY: the context is live, `c_text` is nul-terminated, and `tokens` holds the
            // number of tokens passed as its length.
            let count = unsafe {
                whisper::whisper_tokenize(
                    self.context.as_ptr(),
                    c_text.as_ptr(),
                    tokens.as_mut_ptr(),
                    c_int::try_from(tokens.len())?,
                )
            };
            let count = usize::try_from(count)
                .map_err(|_| eyre::eyre!("whisper.cpp could not tokenize the prompt"))?;
            if count <= budget {
                tokens.truncate(count);
                return Ok(tokens);
            }
        }
        Ok(Vec::new())
    }

    /// What whisper hears in `samples`, 16 kHz mono, timed within them.
    ///
    /// Each 30 s window is conditioned on the prompt alone, never on the text decoded before
    /// it: a window that went wrong would otherwise seed the next with what it repeats or
    /// continues.
    ///
    /// # Errors
    ///
    /// Returns an error when the audio is too long to pass to whisper.cpp or decoding fails.
    #[expect(
        unsafe_code,
        reason = "decoding is a series of FFI calls into whisper.cpp"
    )]
    pub fn decode(&self, samples: &[f32]) -> eyre::Result<Vec<Heard>> {
        let length = Speech::duration_of(samples.len());
        let samples = if samples.len() < SHORTEST {
            let mut padded = samples.to_vec();
            padded.resize(SHORTEST, 0.0);
            Cow::Owned(padded)
        } else {
            Cow::Borrowed(samples)
        };
        let count = c_int::try_from(samples.len())?;
        let prompt_tokens = c_int::try_from(self.prompt.len())?;
        // SAFETY: the default parameters take no input.
        let mut params = unsafe {
            whisper::whisper_full_default_params(
                whisper::whisper_sampling_strategy_WHISPER_SAMPLING_GREEDY,
            )
        };
        params.n_threads = self.threads;
        params.translate = false;
        params.no_context = true;
        params.print_special = false;
        params.print_progress = false;
        params.print_realtime = false;
        params.print_timestamps = false;
        params.suppress_blank = true;
        params.suppress_nst = true;
        params.detect_language = false;
        params.language = self
            .language
            .as_deref()
            .map_or(c"auto".as_ptr(), CStr::as_ptr);
        if self.prompt.is_empty() {
            params.n_max_text_ctx = 0;
        } else {
            params.prompt_tokens = self.prompt.as_ptr();
            params.prompt_n_tokens = prompt_tokens;
            params.carry_initial_prompt = true;
            params.n_max_text_ctx = prompt_tokens + 1;
        }
        // SAFETY: the context is live, `samples` holds `count` floats, and the language and the
        // prompt tokens `params` points to are owned by `self` and outlive the call.
        let status = unsafe {
            whisper::whisper_full(self.context.as_ptr(), params, samples.as_ptr(), count)
        };
        eyre::ensure!(status == 0, "whisper.cpp stopped with code {status}");

        // SAFETY: the context is live and holds the result of the call above; every index read
        // is below the count it reports, and each text is copied out before the next call.
        let heard: Vec<Heard> = unsafe {
            let context = self.context.as_ptr();
            (0..whisper::whisper_full_n_segments(context))
                .filter_map(|index| {
                    let text = whisper::whisper_full_get_segment_text(context, index);
                    let text = clean(
                        &NonNull::new(text.cast_mut())
                            .map(|text| CStr::from_ptr(text.as_ptr()).to_string_lossy())?,
                    )?;
                    let start = centiseconds(whisper::whisper_full_get_segment_t0(context, index));
                    let end = centiseconds(whisper::whisper_full_get_segment_t1(context, index));
                    // Whisper may time text past the audio it had, into the silence added after it.
                    (start < length).then(|| Heard {
                        start,
                        end: end.clamp(start, length),
                        text,
                    })
                })
                .collect()
        };
        Ok(heard)
    }
}

impl Drop for Whisper {
    #[expect(
        unsafe_code,
        reason = "freeing the context is an FFI call into whisper.cpp"
    )]
    fn drop(&mut self) {
        // SAFETY: the context came from `whisper_init_from_file_with_params` and is freed only
        // here, once.
        unsafe { whisper::whisper_free(self.context.as_ptr()) };
    }
}

/// `text` with its spacing tidied, or `None` when it is no speech: nothing but punctuation, or
/// one annotation of a sound, such as `[BLANK_AUDIO]`, `(music)` or `*laughs*`.
fn clean(text: &str) -> Option<String> {
    let spoken = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let annotation = [('[', ']'), ('(', ')'), ('*', '*')]
        .into_iter()
        .any(|(open, close)| {
            spoken
                .strip_prefix(open)
                .and_then(|rest| rest.strip_suffix(close))
                .is_some_and(|inner| !inner.contains([open, close]))
        });
    (!annotation && spoken.chars().any(char::is_alphanumeric)).then_some(spoken)
}

/// A duration of `value` centiseconds, the unit whisper.cpp gives segment times in.
fn centiseconds(value: i64) -> Duration {
    Duration::from_millis(u64::try_from(value).unwrap_or(0).saturating_mul(10))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A segment that is only an annotation of a sound is dropped, and speech is kept whole.
    #[test]
    fn only_spoken_text_is_kept() {
        assert_eq!(clean(" [BLANK_AUDIO]"), None);
        assert_eq!(clean(" (music)"), None);
        assert_eq!(clean(" *laughs*"), None);
        assert_eq!(clean(" ..."), None);
        assert_eq!(
            clean(" It (the panel)  moves."),
            Some("It (the panel) moves.".to_owned())
        );
        assert_eq!(
            clean(" (click Save) and (close the window)"),
            Some("(click Save) and (close the window)".to_owned())
        );
    }
}
