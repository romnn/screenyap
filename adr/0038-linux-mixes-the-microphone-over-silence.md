# 38. Linux mixes the microphone over silence

**Status:** accepted · **Date:** 2026-12-09 · **Amends:** the muxing in [ADR 28](0028-a-recording-is-never-lost.md)

## Context

`mp4mux` interleaves the video and the audio by time, so it writes a fragment only once both tracks have reached its end.
A microphone that stops delivering without ending its stream, as a stalled PulseAudio or PipeWire source does, therefore held back every video fragment until it delivered again or the take stopped, and a stop waited for the microphone's end of stream, which a stalled source never sends ([#53](https://github.com/romnn/screenyap/issues/53)).
A crash during such a stall lost the screen recorded since the microphone stopped.

## Decision

On Linux the microphone is mixed over a live silent source by `audiomixer` before the AAC encoder, so the audio track never stops.

- The mixer waits 2 seconds for microphone audio that comes late before it fills the time with silence; the microphone's buffers carry the time they reached the pipeline, so only a stretch in which its queue's thread was starved for longer arrives too late.
- A take counts as started only once the microphone has delivered audio, as well as once the encoder has put out a frame, so a take never starts on silence alone.
- A stop ends the microphone's stream at its queue, behind everything it has delivered, before it ends the pipeline's, so it never waits for a microphone that stalled.

## Consequences

A microphone that stalls costs its own stretch of audio, which plays as silence, and nothing else: the video keeps reaching the disk, and the stop finishes.
While the microphone stalls, the video's fragments reach the disk 2 seconds later than they would otherwise.
Audio the microphone delivers more than 2 seconds late is dropped rather than shifting the rest of the track.
The last few milliseconds of audio that are still inside `pulsesrc`, `audioconvert` and `audioresample` at the stop are not in the file.
