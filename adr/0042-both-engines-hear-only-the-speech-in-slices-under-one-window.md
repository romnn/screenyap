# 42. Both engines hear only the speech, in slices under one window

**Status:** accepted · **Date:** 2026-12-11 · **Amends:** the upload in [ADR 8](0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md), [ADR 31](0031-the-built-in-engine-hears-only-the-speech-at-a-normal-level.md), [ADR 33](0033-the-built-in-engine-runs-whisper-cpp-itself-with-the-configured-language-and-vocabulary.md) and [ADR 36](0036-audio-without-detected-speech-is-not-transcribed.md), which applied to the built-in engine alone

## Context

The endpoint got each piece of a take's audio whole, pauses included, in requests of up to 30 minutes.
Whisper decodes 30 s windows, each conditioned on the text before it, and writes text nobody said into long pauses and at the end of a window, then repeats it in the windows after.
Takes came back with one sentence six times over, segments of 0 ms, and "They could be useful. That's it. Thank you." where the speaker asked for something else ([#61](https://github.com/romnn/screenyap/issues/61)).
An agent reads the transcript as what was said.
The built-in engine already heard only the speech, in slices under one window, and the same take sent to the endpoint that way came back without a repeated or invented line.

## Decision

What an engine hears is decided once, before either engine runs, and both hear the same thing:

- Silero finds the speech in each piece of audio; everything else is muted, and each stretch of speech is raised to a normal level, as ADR 31 describes.
- The speech is cut into slices of at most 28 s, at the pauses between stretches, as ADR 33 describes, and each slice is transcribed on its own: the endpoint gets one request per slice, and no slice is conditioned on another.
- A piece in which Silero finds no speech is not transcribed, by either engine (ADR 36).
- Where speech detection cannot run, its model cannot be downloaded or the build has no `local-whisper` feature, all of a piece is heard as recorded, cut every 28 s: raising it would raise its noise too, which Whisper writes text into ([#68](https://github.com/romnn/screenyap/issues/68)).

## Consequences

The endpoint no longer hears the pauses it invented text in, and one window that goes wrong no longer seeds the next.
The three takes of #61, transcribed again this way at the same endpoint, came back without a repeated, empty or invented line, although some slices hold pauses of up to 10 s, muted.
Every take now needs the 1 MB Silero model, downloaded the first time a take is transcribed rather than when the endpoint first fails; without it the endpoint hears everything, in 28 s slices.
Speech detection now runs on every take, and whisper.cpp's log, a line for each stretch it finds, goes to screenyap's trace level.
A reply too quiet for Silero is missing from the transcript of both engines; the video still has it.
A take sends one request per 28 s of speech or less, one after another, instead of one per 30 minutes.
A word at a 28 s cut in continuous speech can be split between two slices.
