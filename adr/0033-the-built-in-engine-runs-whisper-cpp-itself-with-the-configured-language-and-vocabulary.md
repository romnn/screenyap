# 33. The built-in engine runs whisper.cpp itself, with the configured language and vocabulary

**Status:** accepted; the slices amended by [ADR 42](0042-both-engines-hear-only-the-speech-in-slices-under-one-window.md), which gives the endpoint the same slices · **Date:** 2026-12-09 · **Supersedes:** the built-in engine in [ADR 8](0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md) · **Amends:** [ADR 31](0031-the-built-in-engine-hears-only-the-speech-at-a-normal-level.md)

## Context

Whisper mishears words it does not know, such as product names and terms from another language: "egg tartan" for "Eckdaten", "cloud code" for "Claude Code" ([#62](https://github.com/romnn/screenyap/issues/62)).
A language and a prompt that lists the terms fix that, at the endpoint and in whisper.cpp alike.
Clipy's `clipy-local-stt`, the built-in engine, takes neither for `whisper-small`: it detects the language from the first piece with speech, and leaves its dictionary prompt off by default.

Whisper conditions each 30 s window on the text decoded before it, so one wrong window seeds the next with what it repeats or continues ([#61](https://github.com/romnn/screenyap/issues/61)).
Clipy avoids that with pieces under 28 s, no context between pieces, and a text context that holds only the prompt.

## Decision

screenyap calls whisper.cpp through `whisper-rs-sys` itself, the same binding Silero already runs on ([ADR 31](0031-the-built-in-engine-hears-only-the-speech-at-a-normal-level.md)), and drops Clipy.

- **Slices.** Each piece of audio is muted outside its speech and raised to a normal level as ADR 31 says, then decoded in slices of at most 28 s: stretches of speech share a slice when they fit, cut at the pauses between them, and a longer stretch, or a piece without detected speech, is cut every 28 s.
  A slice shorter than 0.5 s gets silence after it, which whisper.cpp needs, and text it times into that silence is dropped.
- **Conditioning.** No window is conditioned on text decoded before it: the prompt is carried into each window, and the text context is the prompt's size.
  whisper.cpp still leaves the prompt out of a window it retries at a high temperature and of a last window of 5 s or less, so the vocabulary is a hint, not a guarantee.
  The prompt names the vocabulary in order, its last terms left out when it would not fit the half of the text context Whisper keeps for one.
- **Language and vocabulary.** `transcription.language`, a two-letter code, and `transcription.vocabulary`, a list of terms, go to the endpoint as `language` and `prompt`, and to whisper.cpp as its language and prompt.
  Without a language, whisper.cpp detects it in each slice.
- **Model.** `whisper-small` as ggml q5_1, from the same pinned URL and checksum as before, in the same folder, so a model already downloaded is used as it is.
  The download stops only when nothing arrives for 30 s, never after a total time.

## Consequences

The fallback hears the same language and terms as the endpoint.
Without `transcription.language`, a short slice can be detected as another language; setting it avoids that.
A word at a 28 s cut in continuous speech can be split between two slices.
`local_model` accepts only `whisper-small`, the one model the built-in engine ran before.
The crate still stays off crates.io ([ADR 19](0019-releases-are-built-on-each-platform-and-published-by-a-script.md)): the optional `tracing-perfetto` comes from git.
A crash inside whisper.cpp ends the daemon, as it did inside Clipy's engine; the take is on disk, and `screenyap recover` transcribes it again.
