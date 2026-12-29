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
  It is not a cache, which may be emptied, and only the user can look into it, as they may have arranged for `output_dir`.
- Once its document is written, the whole folder moves to `output_dir` with a rename, so it appears there in one step.
- On another disk, it is copied to a hidden name in `output_dir` and then renamed, and the original goes last.
  Before it goes, each copied file is synced through the handle that wrote it, and each folder in which something changed after that.
- A name that a folder, a file or a link has in `output_dir` gets a numbered suffix; at most an empty folder is replaced.
- A take that cannot be finished or moved stays whole where it is.
  The notification names that folder and the reason, and for a take that was just recorded the clipboard gets that folder.
- When the daemon starts, it finishes and moves every take that was left behind and was made with the same configuration file, before it delivers a take of its own.
  A link beside each take says which file that is.
  A take made with another one stays, since that one may name another folder and another service for the transcript.
  It says where each one is now, or where it still is and why, and leaves the clipboard as it is.
  Quitting screenyap waits for the takes of this run, and for the one that was left behind and is being finished.
- `screenyap recover <FOLDER>` finishes one take while screenyap does not run, with the configuration it is given.
  A folder anywhere else gets its document and stays where it is.
- One process at a time works on the takes in screenyap's own folder: the daemon as long as it runs, or `recover`.
  One lock on that folder says so, instead of the lock on each take's video in [ADR 27](0027-screenyap-recover-finishes-a-folder-whose-take-did-not-finish.md), which a take had only once its video existed.
- The disk that has to have room during a take is the one with screenyap's own folder.

## Consequences

A folder in `output_dir` with a recording's name is always a finished recording.
No notification holds a command, so nothing the daemon knows has to be passed on to a shell.
A take that cannot be finished, such as one whose video cannot be read, or that waits for another configuration, is reported at every start until its folder is removed.
The first take of a run is delivered after the takes that were left behind.
Someone whose home is on a small disk needs the room there while recording, even if `output_dir` is on a large one.
`screenyap recover` refuses a take of a screenyap that is running, which tries again by itself only when it starts.
A program that syncs `output_dir` sees the copy from another disk under its hidden name unless it is told to leave out `.screenyap-*`, and a daemon that is killed during the copy leaves it there.
No place outside `output_dir` is certain to be on the same disk and writable.
When the system crashes or the disk fails after the copy got its name and before the original is gone, the recording is in both places and is delivered a second time, which is better than losing it.
