# 40. macOS cuts the hidden stretch too

**Status:** accepted · **Date:** 2026-12-09 · **Amends:** the macOS recording in [ADR 23](0023-a-key-hides-everything-screenyap-draws.md)

## Context

On Linux, hiding the drawings cuts the hidden stretch out of the video and the audio, and the stop cuts at the press ([ADR 29](0029-a-take-ends-at-the-press-and-saves-in-the-background.md)).
macOS kept recording, because its `AVAssetWriter` took every sample at its host-clock time, so what was said while hidden stayed in the take and the stop chime could reach the end of the video ([#26](https://github.com/romnn/screenyap/issues/26)).

## Decision

On macOS the capture's timeline owns the cuts as on Linux: `Capture::pause` and `resume` mark them at the host clock's time, and the writer gets every time moved back by the cuts before it.

- A screen image from inside a cut is never written, and never pushes out an earlier one still waiting for the writer; the last image repeats only outside a cut.
- A stop while hidden ends the file, and the duration screenyap reports, at the start of the cut, with the audio before it, rather than at the last frame.
- A cut is read off the clock and set while the capture queue writes nothing, so no sample written before it starts after it.
- A microphone sample from inside a cut, or reaching into one, is dropped whole, which loses a few milliseconds of sound at each edge of a cut; a later sample is copied with its time moved back.

## Consequences

On macOS, whatever is said while hidden is not in the recording or its transcript, and the stop chime is cut, as on Linux.
A cut's edges lose up to one microphone buffer of sound, where Linux joins the samples on either side of it.
After a cut the video shows the screen from before it until the screen next changes, as on Linux, so a page changed while hidden on a screen that then stays idle shows late ([#28](https://github.com/romnn/screenyap/issues/28)).
A cut waits for an append in progress before it starts.
This has run only through CI, not on a Mac.
