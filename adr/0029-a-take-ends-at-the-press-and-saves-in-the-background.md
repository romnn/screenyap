# 29. A take ends at the press and saves in the background

**Status:** accepted; the macOS chime amended by [ADR 40](0040-macos-cuts-the-hidden-stretch-too.md), whose cut leaves it out · **Date:** 2026-12-07 · **Amends:** [ADR 21](0021-a-chime-marks-a-recordings-start-and-stop.md)

## Context

Stopping a take waited for its video to be finalized before anything answered the press, and the daemon handled no key meanwhile ([#49](https://github.com/romnn/screenyap/issues/49)).
On a busy machine that took from 12 s to over 30 s. Then a 30 s timer tore the capture down and lost the take ([#48](https://github.com/romnn/screenyap/issues/48)), and a second press, made because nothing seemed to happen, started an unwanted take.

## Decision

- The press ends the take at once: the capture's timeline is cut there, before anything waits on the desktop, so nothing captured afterwards reaches the video; then the overlay goes, the stop chime plays and a notification says the recording is being saved.
  The chime follows the cut, so the microphone does not record it.
- The still searches, finalizing the video and the transcript run in the background, with no deadline: a busy machine takes as long as it needs, and nothing is torn down on a timer ([ADR 28](0028-a-recording-is-never-lost.md)).
- Until the video is finalized, a press of the recording key starts nothing and says the last recording is still being saved.
- Only stopping the capture ends its stream; a source that ends or fails on its own is reported, and the take stops as if the key were pressed.
- A capture that ends with an error, its own or a source's, is still delivered: its document is Partial and names the error.

## Consequences

The daemon answers every key while it saves.
On macOS, whose capture has no cut yet ([#26](https://github.com/romnn/screenyap/issues/26)), the stop chime can reach the end of the video.
A capture that never finishes keeps the next take from starting until screenyap restarts, and its video plays up to its last fragment, which `screenyap recover` finishes.
