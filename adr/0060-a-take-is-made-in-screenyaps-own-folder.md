# 60. A take is made in screenyap's own folder and moved to the user's once it is finished

**Status:** accepted · **Date:** 2026-12-28 · **Amends:** where a take is until it is finished in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md), who finishes a take that did not finish and where it goes in [ADR 27](0027-screenyap-recover-finishes-a-folder-whose-take-did-not-finish.md), and which disk has to have room in [ADR 53](0053-a-take-leaves-room-on-the-disk-for-its-document.md)

## Context

A take was made in `output_dir`, where its video grows by a fragment every second ([ADR 28](0028-a-recording-is-never-lost.md)).
A program that syncs that folder passes on each new version of the video: in a take of 5 minutes, another device received it 70 times and copied about 1 GB for a file of 55 MB ([#162](https://github.com/romnn/screenyap/issues/162)).
Until the take ended, that device had a video without its document.

`output_dir` was both where a take is made and where it is handed over.

A take made anywhere else is in a folder the user never looks at for as long as it is not finished.
A command that finishes it has to be given what the daemon knew: its configuration file, and the folder that a relative path in it starts from.

## Decision

- A take is made in screenyap's own folder, `screenyap/takes` in the user's state directory, or on macOS, which has none, in `~/Library/Application Support`.
  It is not a cache, which may be emptied.
- Once its document is written, the whole folder moves to `output_dir` with a rename, so it appears there in one step.
- On another disk, it is copied to a hidden name in `output_dir` and then renamed, and the original goes last.
  Before the rename, and again before the original goes, screenyap waits until that disk has everything written to it, with `syncfs` on Linux and `fsync_volume_np` on macOS.
  It asks the disk, not each folder it believes to be new.
  Each copied file is synced by itself too, which is where a failed write is reported: `syncfs` reports none before Linux 5.8.
- A name that a folder, a file or a link has in `output_dir` gets a numbered suffix; at most an empty folder is replaced.
- A take that cannot be finished or moved stays whole where it is.
  The notification names that folder and the reason, and for a take that was just recorded the clipboard gets that folder.
- When the daemon starts, it finishes and moves every take that was left behind, before it delivers a take of its own.
  It says where each one is now, or where it still is and why, and leaves the clipboard as it is.
- `screenyap recover <FOLDER>` does the same for one take, at once.
  A folder anywhere else gets its document and stays where it is.
- The lock of [ADR 27](0027-screenyap-recover-finishes-a-folder-whose-take-did-not-finish.md) is held until the folder is moved, and the daemon takes it for every take that was left behind before its first take starts.
- The disk that has to have room during a take is the one with screenyap's own folder.

## Consequences

A folder in `output_dir` is always a finished recording.
No notification holds a command, so nothing the daemon knows has to be passed on to a shell.
A take that cannot be finished, such as one whose video cannot be read, is reported at every start until its folder is removed.
The first take of a run is delivered after the takes that were left behind.
Someone whose home is on a small disk needs the room there while recording, even if `output_dir` is on a large one.
Waiting for a whole disk also waits for what other programs wrote to it.
A program that syncs `output_dir` may see the copy from another disk under its hidden name, and a daemon that is killed during the copy leaves it there.
When the system crashes or the disk fails after the copy got its name and before the original is gone, the recording is in both places and is delivered a second time, which is better than losing it.
