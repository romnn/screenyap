# 61. A broken index is cut off when a take is finished

**Status:** accepted · **Date:** 2026-12-29 · **Amends:** what a file that is cut off still plays in [ADR 28](0028-a-recording-is-never-lost.md)

## Context

[ADR 28](0028-a-recording-is-never-lost.md) relies on a fragmented video playing up to its last fragment wherever it breaks off.
ffmpeg does not: if the file ends inside the index of a fragment (`moof`), it refuses the whole video, and with it every player built on ffmpeg and the commands `recording.arec` gives to agents.
A power cut left such a file, since a disk has a file up to any of its blocks ([#170](https://github.com/romnn/screenyap/issues/170)).
In a recording of a still screen, almost a third of the file is indexes.

## Decision

Whoever finishes a take, the daemon or `screenyap recover`, first cuts off the last index if it is not whole.
Nothing else is cut off: a video that breaks off anywhere else, inside a fragment's pictures included, plays up to there.

## Consequences

A take that was cut off anywhere plays once it is finished.
Until then, its video may not open.
On macOS the index follows its pictures, so up to a second of them goes with it, which ffmpeg could read in some of the files it does open.
