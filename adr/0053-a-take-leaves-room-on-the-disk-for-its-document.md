# 53. A take leaves room on the disk for its document

**Status:** accepted; the disk amended by [ADR 60](0060-a-take-is-made-in-screenyaps-own-folder.md), and what counts as written by [ADR 65](0065-the-encoded-video-waits-for-a-busy-disk.md) · **Date:** 2026-12-25 · **Amends:** the free space that frames of speech leave in [ADR 35](0035-speech-away-from-drawings-gets-a-frame-of-the-screen.md)

## Context

A take that filled the disk ended without its document, and its drawings and its transcript were lost with it, since they live only in memory until the document is written ([#122](https://github.com/romnn/screenyap/issues/122)).
Only the frames of speech left room for the document, while the video, which is what fills a disk, wrote until nothing was left.

## Decision

- Everything a take writes leaves 256 MB and 1024 files for its document, and the video leaves another 256 MB for the pictures saved after it.
- A take looks once a second whether the disk still has that room, and ends when it does not, as if the key were pressed.
  It is delivered with its drawings and its transcript, as Partial with the reason, and the notification says so.
- A take does not start without that room.
- A picture that the room for the document does not allow is left out and logged.
- A disk that cannot say how full it is counts as having room, for the video as for the pictures, since ending a take for no reason is worse.

## Consequences

screenyap records nothing on a disk with less than 512 MB free, where it recorded a short take before.
Another program that writes more than that within a second can still leave no room.
