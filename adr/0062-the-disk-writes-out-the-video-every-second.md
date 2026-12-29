# 62. The disk writes out the video every second

**Status:** accepted · **Date:** 2026-12-29 · **Amends:** what reaches the disk while a take is made in [ADR 28](0028-a-recording-is-never-lost.md)

## Context

screenyap handed each second of the video to the system, which keeps what was written in memory for about half a minute before the disk gets it.
A killed screenyap loses nothing by that, but a power cut or a crash of the machine does.
In a virtual machine whose power was cut, a take of 20 seconds was gone, and one of 125 seconds lost its last 34 ([#168](https://github.com/romnn/screenyap/issues/168)).

## Decision

- While a take is made, screenyap has the disk write out the video every second, the length of a fragment, and once more before the document says that the take is finished.
- The recording never waits for that.
  A sync runs beside the capture, and the next one starts only after it, since a busy disk can take many seconds for one.
- On Linux, the finished video waits for the file in a queue without a bound, as a sync can keep a write to the same file waiting.

## Consequences

A power cut loses about the last second of a take, or on a busy disk what it had not written out yet.
On a disk that writes slower than the video comes, about 1 MB a second, the video waits in memory.
