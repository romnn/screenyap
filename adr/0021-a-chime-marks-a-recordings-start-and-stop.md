# 21. A chime marks a recording's start and stop

**Status:** accepted · **Date:** 2026-12-05 · **Amends:** the feedback in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

[ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md) gives feedback only through the overlay and notifications, so nothing tells the user that a recording started or stopped without looking at the screen.
A chime would, but with speakers the microphone hears whatever plays while it records, and the recording is for an agent that reads its transcript.

## Decision

- Two short notes, rising to start and falling to stop, the same on every platform: `chime.rs` synthesizes them and wraps them as WAV, and each platform's `sound.rs` plays them.
- The capture plays the start chime once the screen to record is settled, every dialog included, and it has finished before the microphone opens, so a take that never starts never chimes; the stop chime plays once the capture has stopped.
  The daemon handles one toggle at a time, so a recording started right after a stop waits for the stop chime.
- Linux plays through `pulsesink`, whose end of stream comes once the sound server has played the last sample; `autoaudiosink` could fall back to a sink that ends at once.
  macOS plays through `NSSound` and waits for its delegate's report that the sound finished.
- A sound that cannot play, or does not finish within two seconds of its length, a stalled sound server included, is stopped and logged, and the recording goes on; one given up on never plays later.
- `sounds = false` in `config.toml` turns both off.

## Consequences

The start adds about 0.3 seconds before the capture begins.
That the sound has finished is a software ordering: the output's own latency and the room's echo can still reach the microphone in its first milliseconds.
