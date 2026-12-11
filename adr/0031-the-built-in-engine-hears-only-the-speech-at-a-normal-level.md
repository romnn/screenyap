# 31. The built-in engine hears only the speech, at a normal level

**Status:** accepted; amended by [ADR 33](0033-the-built-in-engine-runs-whisper-cpp-itself-with-the-configured-language-and-vocabulary.md), which runs whisper.cpp itself, so Silero no longer goes through Clipy's, and by [ADR 36](0036-audio-without-detected-speech-is-not-transcribed.md), which transcribes none of a piece Silero finds no speech in, and by [ADR 42](0042-both-engines-hear-only-the-speech-in-slices-under-one-window.md), which gives the endpoint the same speech · **Date:** 2026-12-07 · **Amends:** the built-in engine in [ADR 8](0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md)

## Context

The built-in engine, Clipy's whisper.cpp, skips every 0.4 s in which no sample reaches -30 dBFS as silence.
A quiet microphone records whole takes under that level: the user's takes peak at -31 to -38 dBFS.
So when the endpoint failed, the fallback reported no speech for a take full of it ([#57](https://github.com/romnn/screenyap/issues/57)).
A gain chosen from the take's levels alone cannot tell quiet speech from noise, clicks or long silence: each rule tried had a take it failed on.

## Decision

Before the built-in engine runs, each piece of audio is prepared in two steps.

1. Silero finds the speech, through the whisper.cpp that Clipy already links (`whisper-rs-sys`, pinned to Clipy's version), with a lower threshold than whisper.cpp's default and 200 ms kept around each stretch.
   Everything else is muted.
2. Each stretch of speech quieter than -18 dBFS RMS is raised on its own to that level, by at most 40 dB, and samples pushed past full scale are clipped.
   Louder stretches are left as they are, since turning one down could take a quiet word in it under the engine's silence gate.

When Silero finds no speech in a piece, or cannot run, nothing is muted: the whole piece is raised to that level and reaches Whisper, as it would reach the endpoint.

The Silero model, v6.2.0 from `ggml-org/whisper-vad` at a pinned commit, is downloaded with a pinned checksum the first time it is needed, to the same folder as the Whisper model, and checked again before each use.

## Consequences

On the user's quiet takes, the fallback transcribes what the endpoint does.
Whisper hears less of the noise between stretches of speech, where it invented repeated phrases on one of the user's takes.
Speech Silero misses in a piece where it finds other speech is muted; the generous threshold and padding make that rare.
The first fallback downloads about 1 MB more.
