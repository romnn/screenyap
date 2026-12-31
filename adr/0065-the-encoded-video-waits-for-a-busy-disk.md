# 65. The encoded video waits for a busy disk

**Status:** accepted · **Date:** 2026-12-31 · **Amends:** what waits in memory in [ADR 28](0028-a-recording-is-never-lost.md), and the room a take leaves in [ADR 53](0053-a-take-leaves-room-on-the-disk-for-its-document.md)

## Context

On Linux the encoded video had a queue of a second before the file.
When a busy disk kept a write waiting for longer, the encoder stood still, and once the three seconds of uncompressed frames before it were full, the oldest were dropped.
In a virtual machine a write took 11 seconds, and the video had a gap of 4.7 ([#176](https://github.com/romnn/screenyap/issues/176)).

## Decision

- Up to 500 MB or 300,000 frames of encoded video wait for the disk, whichever comes first.
  When they are full, the encoder waits and frames are dropped as before, so a disk that never comes back does not fill the memory.
- Up to 50 MB or 300,000 packets of encoded sound wait too, which had no bound.
  When they are full, sound is lost, and the take ends as Partial with the reason, as when the microphone fails.
- The numbers count as well as the bytes, since a frame of a still screen and a packet of silence take far more memory than their few bytes.
- What waits counts as written when a take looks whether the disk has room.

The queue is before `mp4mux`: one after it would lose whole fragments when `mp4mux` fails.

## Consequences

Real recordings take about 0.14 MB a second, so 500 MB are about an hour; a screen that changes all the time takes more.
The sound lasts for up to 106 minutes.
Together with the uncompressed frames, a recording can hold a little more than 1 GB in memory while the disk hangs.
A stop and a quit wait until the disk has taken it all.
What waits is lost when screenyap is killed, as the frames were that had been dropped instead.
On macOS `AVAssetWriter` decides how much it holds.
