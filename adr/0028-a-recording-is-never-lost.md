# 28. A recording is never lost

**Status:** accepted; the muxing amended by [ADR 38](0038-linux-mixes-the-microphone-over-silence.md), which mixes the microphone over silence so a stalled microphone holds back nothing, and by [ADR 58](0058-macos-writes-its-video-as-quicktime-fragments.md), which changes the file on macOS, and by [ADR 61](0061-a-broken-index-is-cut-off-when-a-take-is-finished.md), which cuts off what is broken of the last index, and by [ADR 62](0062-the-disk-writes-out-the-video-every-second.md), which has the disk write out the video every second, and by [ADR 65](0065-the-encoded-video-waits-for-a-busy-disk.md), which bounds what waits in memory for the disk · **Date:** 2026-12-07 · **Amends:** [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md) and [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)

## Context

Recording feedback is real work for the user, often many minutes of it.
On 2026-12-07 a 3-minute take on a busy Linux machine was lost ([#48](https://github.com/romnn/screenyap/issues/48)): `mp4mux` wrote a plain MP4, whose index comes last, the stop waited 30 s for it, then tore the pipeline down, and the file was left without an index that any player needs.
The microphone had already lost most of its audio, because the muxer's wait for the video encoder blocked it ([#47](https://github.com/romnn/screenyap/issues/47)).

## Decision

screenyap's first rule: whatever the user recorded is on disk and plays, whatever else fails.
A crash, a kill, a stop that never finishes, lost audio or a missing still makes a take partial, never lost.

- The video is a fragmented MP4, still `recording.mp4` with H.264 and AAC, written as the take goes: a fragment every second, appended and never rewritten.
  A file cut off at any point plays up to its last fragment.
  On Linux `mp4mux` writes it with `fragment-duration=1000` into an unbuffered `filesink`, and at the end rewrites only the header, in place at the same size; on macOS `AVAssetWriter` writes it with a one-second `movieFragmentInterval`.
- No input waits on another: the microphone's backlog queues behind its encoder without a bound, so a slow video encoder never blocks it.
- Nothing that holds recorded data is torn down on a timer.
  A machine that is busy but not deadlocked finishes the take however long that takes.
- Reading a recording keeps everything it can: audio is placed at its own times, with silence where audio was lost, and a file cut off part-way is read up to the cut.

## Consequences

A take interrupted at any point can be finished with `screenyap recover` ([ADR 27](0027-screenyap-recover-finishes-a-folder-whose-take-did-not-finish.md)).
A fragmented MP4 takes a few hundred bytes more per second than a plain one.
A video encoder stalled for a long time holds the microphone's encoded audio in memory, about 10 KB a second, until it catches up.
The two tracks still meet in one muxer: a microphone that stops delivering without ending holds back the video's fragments until it delivers again or the take stops ([#53](https://github.com/romnn/screenyap/issues/53)).
