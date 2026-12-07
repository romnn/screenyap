# 31. The built-in engine hears only the speech, at a normal level

**Status:** accepted · **Date:** 2026-12-07 · **Amends:** the built-in engine in [ADR 8](0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md)

## Context

The built-in engine, Clipy's whisper.cpp, skips every 0.4 s in which no sample reaches -30 dBFS as silence.
A quiet microphone records whole takes under that level: the user's takes peak at -31 to -38 dBFS.
So when the endpoint failed, the fallback reported no speech for a take full of it ([#57](https://github.com/romnn/screenyap/issues/57)).
A gain chosen from the take's levels alone cannot tell quiet speech from noise, clicks or long silence: each rule tried had a take it failed on.

## Decision

Before the built-in engine runs, each piece of audio is prepared in two steps.

1. Silero finds the speech, through the whisper.cpp that Clipy already links (`whisper-rs-sys`, pinned to Clipy's version), with a lower threshold than whisper.cpp's default and 200 ms kept around each stretch.
   Everything else is muted.
2. The piece is scaled so the speech's level reaches -18 dBFS RMS, by at most 40 dB up or 20 dB down.
   Samples pushed past full scale are clipped.

The Silero model, v6.2.0 from `ggml-org/whisper-vad` at a pinned commit, is downloaded with a pinned checksum the first time it is needed, to the same folder as the Whisper model.
Without it, all of the audio counts as speech: it is normalized as a whole and nothing is muted.

## Consequences

On the user's quiet takes, the fallback transcribes what the endpoint does.
Whisper no longer hears the noise between stretches of speech, where it used to invent repeated phrases.
Speech Silero misses is lost from the fallback's transcript; the generous threshold and padding make that rare.
The first fallback downloads about 1 MB more.
