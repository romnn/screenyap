# 58. macOS writes its video as QuickTime fragments

**Status:** accepted · **Date:** 2026-12-28 · **Amends:** the file macOS writes in [ADR 28](0028-a-recording-is-never-lost.md), and how a take's length is read in [ADR 27](0027-screenyap-recover-finishes-a-folder-whose-take-did-not-finish.md)

## Context

A take has to play up to its last fragment when screenyap is killed, so ADR 28 has `AVAssetWriter` write an MPEG-4 file with a `movieFragmentInterval` of one second.
On GitHub's Macs most such recordings ended by themselves after two to four seconds ([#159](https://github.com/romnn/screenyap/issues/159)): the writer failed with `AVFoundationErrorDomain -11800, NSOSStatusErrorDomain -16341`.

A small program that writes a five-second video the way screenyap does, on those Macs with macOS 15.8.3 and 26.7.3, gave:

| What it writes | Runs that failed |
| --- | --- |
| an MPEG-4 file in fragments | 23 of 28 |
| a QuickTime movie in fragments | 0 of 28 |
| an MPEG-4 file in one piece | 0 of 28 |
| MPEG-4 segments for HLS, appended by the program | 0 of 28 |

Apple does not document the error; [#159](https://github.com/romnn/screenyap/issues/159) links other screen recorders that report it.

## Decision

On macOS `AVAssetWriter` writes a QuickTime movie, with a fragment every second as before.
Its name stays `recording.mp4`: the tracks are the same H.264 and AAC, `ffmpeg` and AVFoundation go by the content, and one name on every platform is what a recording folder promises.

The header of a movie cut off on macOS states the length of its first fragment only, so a file with fragments after its header is as long as its packets reach, on every platform.
Any other file is as long as its header states, if it states a length.

## Alternatives

- **An MPEG-4 file in one piece** is lost when screenyap is killed.
- **HLS segments** arrive in memory for screenyap to write, and in the program's files the video started 350 ms later than the sound.
- **Turning the finished movie into an MPEG-4 file** writes the whole take a second time, a step that can fail.

## Consequences

A take that is stopped leaves a QuickTime movie in one piece.
A program that accepts only MPEG-4 files refuses it, despite its name.
