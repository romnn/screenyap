# 21. A chime marks a recording's start and stop

**Status:** accepted; when the stop chime plays amended by [ADR 29](0029-a-take-ends-at-the-press-and-saves-in-the-background.md), and when the start chime plays by [ADR 44](0044-the-start-chime-means-the-take-records.md) · **Date:** 2026-12-05 · **Amends:** the feedback in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

[ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md) gives feedback only through the overlay and notifications, so nothing tells the user that a recording started or stopped without looking at the screen.
A chime would, but with speakers the microphone hears whatever plays while it records, and the recording is for an agent that reads its transcript.

## Decision

- Two short notes, rising to start and falling to stop, the same on every platform: `chime.rs` synthesizes them and wraps them as WAV, and each platform's `sound.rs` plays them.
- The capture plays the start chime once the screen to record is settled, every dialog included, and it has finished before the capture starts and the microphone opens; the stop chime plays once the capture has stopped.
  A capture that then fails to start has chimed all the same.
  The daemon handles one toggle at a time, so a recording started right after a stop waits for the stop chime.
- Linux plays through `pulsesink`, whose end of stream comes once the sound server has played the last sample; `autoaudiosink` could fall back to a sink that ends at once.
  macOS plays through `NSSound` and waits for its delegate's report that the sound finished.
- A sound that cannot play, or does not finish within two seconds of its length, is stopped and logged, and the recording goes on.
  An audio output that takes more than a second to open is given up, and a lock between the player and the caller makes sure a sound given up on never starts; one that started is waited for until it has stopped, so nothing plays once the microphone opens.
- `sounds = false` in `config.toml` turns both off.

## Consequences

The start adds about 0.3 seconds before the capture begins.
That the sound has finished is a software ordering: the output's own latency and the room's echo can still reach the microphone in its first milliseconds.
