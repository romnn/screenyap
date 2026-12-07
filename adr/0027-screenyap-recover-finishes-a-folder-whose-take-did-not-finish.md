# 27. `screenyap recover` finishes a folder whose take did not finish

**Status:** accepted · **Date:** 2026-12-07 · **Amends:** the requirements in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

A take that fails while it stops, or whose daemon dies, leaves a folder with a video but without `recording.arec` or a transcript ([#48](https://github.com/romnn/screenyap/issues/48)).
The recording is the user's work, and the folder is useless to an agent without its document.

## Decision

- `screenyap recover <FOLDER>` transcribes the folder's `recording.mp4` as the daemon would, writes `recording.arec`, and prints the folder.
- It reads the video's size and length from the file and the take's start from the folder's creation time.
- What lived only in the daemon is not known: the drawings and whether the take recorded the screen or a window.
  The document says so under Capture gaps, gives the source as not known, and its status is Partial.
- It never replaces an existing `recording.arec`.

## Consequences

A folder whose video plays can always be finished afterwards.
A folder recovered this way has no moments, although the video shows the drawings.
