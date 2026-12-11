# 36. Audio without detected speech is not transcribed

**Status:** accepted; amended by [ADR 42](0042-both-engines-hear-only-the-speech-in-slices-under-one-window.md), which leaves such a piece out for the endpoint too · **Date:** 2026-12-09 · **Amends:** [ADR 31](0031-the-built-in-engine-hears-only-the-speech-at-a-normal-level.md)

## Context

ADR 31 raised a whole piece of audio to the level of normal speech when Silero found no speech in it, so a quiet reply Silero missed would still reach Whisper.
For a piece that is only room noise that raised the noise by up to 40 dB, and Whisper wrote text nobody said: 30 s of pink noise at about -50 dBFS came out as "The following video is a video of the first of the three." and "Thank you." ([#68](https://github.com/romnn/screenyap/issues/68)).
An agent reads such lines as feedback.

## Decision

When Silero finds no speech in a piece, the built-in engine transcribes none of it.
When speech detection cannot run, all of the piece still counts as speech, raised as ADR 31 describes.

## Consequences

Silence and room noise yield no transcript lines.
A reply too quiet for Silero is missing from the built-in engine's transcript; the video still has it, and the endpoint, when it answers, hears it.
