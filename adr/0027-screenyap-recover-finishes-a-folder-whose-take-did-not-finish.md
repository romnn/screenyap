# 27. `screenyap recover` finishes a folder whose take did not finish

**Status:** accepted; what is finished and where it goes amended by [ADR 60](0060-a-take-is-made-in-screenyaps-own-folder.md); how the length is read amended by [ADR 58](0058-macos-writes-its-video-as-quicktime-fragments.md) · **Date:** 2026-12-07 · **Amends:** the requirements in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

A take that fails while it stops, or whose daemon dies, leaves a folder with a video but without `recording.arec` or a transcript ([#48](https://github.com/romnn/screenyap/issues/48)).
The recording is the user's work, and the folder is useless to an agent without its document.

## Decision

- `screenyap recover <FOLDER>` transcribes the folder's `recording.mp4` as the daemon would, writes `recording.arec`, and prints the folder.
- The daemon's own delivery and `recover` write the document through one path, which reads the video's size and length from the file: the length the container states, or for a fragmented MP4 cut off early, which states none, where its last whole packet ends.
- The take's start comes from the folder's name, which is the local time it started, or else from when the folder was made.
- What lived only in the daemon is not known: the drawings and whether the take recorded the screen or a window.
  The document says so under Capture gaps, gives the source as not known, makes no claim about the recording pill, and its status is Partial.
- The daemon holds a lock on each take's video from its start until its document is written, and `recover` takes the same lock, so only one of them writes a folder; a crash lets go of the lock.
- The document is created exclusively, so it never replaces an existing `recording.arec`, whoever wrote that.

## Consequences

A folder whose video plays can always be finished afterwards.
A folder recovered this way has no moments, although the video shows the drawings.
