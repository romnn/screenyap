# 61. What is broken of the last index is cut off when a take is finished

**Status:** accepted · **Date:** 2026-12-29 · **Amends:** what a file that is cut off still plays in [ADR 28](0028-a-recording-is-never-lost.md)

## Context

[ADR 28](0028-a-recording-is-never-lost.md) relies on a fragmented video playing up to its last fragment wherever it breaks off.
If the file ends inside the index of a fragment (`moof`), ffmpeg can refuse the whole video, and with it every player built on ffmpeg and the commands `recording.arec` gives to agents.
A power cut left such a file, since a disk has a file up to any of its blocks ([#170](https://github.com/romnn/screenyap/issues/170)).
In a recording of a still screen, almost a third of the file is indexes.

## Decision

Whoever finishes a take, the daemon or `screenyap recover`, shortens a video that ends inside an index to the last table of samples (`trun`) that is whole, or to where the index begins.
On macOS the pictures and the sound come before their index, so what a whole table describes still plays.
A video that breaks off anywhere else stays as it is, since it plays up to there.

## Consequences

ffmpeg opens a finished take that was cut off after its first fragment.
Until a take is finished, its video may not open.
