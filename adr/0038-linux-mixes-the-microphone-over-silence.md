# 38. Linux mixes the microphone over silence

**Status:** accepted · **Date:** 2026-12-09 · **Amends:** the muxing in [ADR 28](0028-a-recording-is-never-lost.md)

## Context

`mp4mux` interleaves the video and the audio by time, so it writes a fragment only once both tracks have reached its end.
A microphone that stops delivering without ending its stream, as a stalled PulseAudio or PipeWire source does, therefore held back every video fragment until it delivered again or the take stopped, and a stop waited for the microphone's end of stream, which a stalled source never sends ([#53](https://github.com/romnn/screenyap/issues/53)).
A crash during such a stall lost the screen recorded since the microphone stopped.

## Decision

On Linux the microphone is mixed over a live silent source by `audiomixer` before the AAC encoder, so the audio track never stops.

- The mixer waits up to 3 seconds for the microphone's audio before it fills the time with silence. `pulsesrc` stamps each buffer with the time it was captured, so only audio whose thread was starved for longer comes too late.
- The mixer places every buffer at its own time (`discont-wait=0`, `alignment-threshold=0`) rather than smoothing over a jump in the microphone's timestamps, so the cuts see the times the audio was captured at.
- Time zero stays the microphone's first audio after the screen started, as before; the mixer's output from before it is left out, so silence the mixer stamps from before the microphone started never sets it.
- A stop ends the screen source, the silent source and the microphone's queue, never `pulsesrc` itself, which holds its streaming lock while it waits for audio; the queue ends behind the audio already in it.

## Consequences

A microphone that stalls costs its own stretch of audio, which plays as silence, and nothing else: the video keeps reaching the disk, and the stop finishes.
While the microphone stalls, the video reaches the disk 3 seconds later than it would otherwise, so a crash then loses up to the last 3 seconds besides the last fragment.
Audio the microphone delivers more than 3 seconds after it was captured is dropped rather than shifting the rest of the track.
Audio still inside `pulsesrc`, `audioconvert` and `audioresample` at the stop, a few milliseconds, is not in the file.
Keeping the microphone in a file of its own, joined with the video at the end, would lose no late audio, but it would make every delivery and every recovery a remux and give the two tracks two starts to align.
