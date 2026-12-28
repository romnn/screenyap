# 60. A take is made in screenyap's own folder and moved to the user's once it is finished

**Status:** accepted · **Date:** 2026-12-28 · **Amends:** where a take is until it is finished in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md), what `screenyap recover` finishes in [ADR 27](0027-screenyap-recover-finishes-a-folder-whose-take-did-not-finish.md), and which disk has to have room in [ADR 53](0053-a-take-leaves-room-on-the-disk-for-its-document.md)

## Context

A take was made in `output_dir`, where its video grows by a fragment every second ([ADR 28](0028-a-recording-is-never-lost.md)).
A program that syncs that folder passes on each new version of the video: in a take of 5 minutes, another device received it 70 times and copied about 1 GB for a file of 55 MB ([#162](https://github.com/romnn/screenyap/issues/162)).
Until the take ended, that device had a video without its document.

`output_dir` was both where a take is made and where it is handed over.

## Decision

- A take is made in screenyap's own folder, `screenyap/takes` in the user's state directory, or on macOS, which has none, in `~/Library/Application Support`.
  It is not a cache, which may be emptied.
- Once its document is written, the whole folder moves to `output_dir` with a rename, so it appears there in one step.
  On another disk, it is copied to a hidden name in `output_dir`, synced to the disk, and then renamed; the original goes last.
- A name that is taken in `output_dir` gets a numbered suffix; at most an empty folder is replaced.
- A finished take that cannot be moved stays where it is, and the clipboard and the notification name that folder, the reason and the command that moves it.
- `screenyap recover` finishes a take in screenyap's own folder and moves it, also when only the move is missing.
  A folder anywhere else stays where it is.
- When the daemon starts, a notification names each take that was left behind and the command that finishes it.
- The disk that has to have room during a take is the one with screenyap's own folder.

## Consequences

A folder in `output_dir` is always a finished recording.
Someone whose home is on a small disk needs the room there while recording, even if `output_dir` is on a large one.
A program that syncs `output_dir` may see the copy from another disk under its hidden name.
A crash between that copy's rename and the removal of the original leaves the recording in both places, and `recover` then delivers it a second time.
