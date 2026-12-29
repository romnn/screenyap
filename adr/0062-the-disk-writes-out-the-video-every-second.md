# 62. The disk writes out the video every second

**Status:** accepted · **Date:** 2026-12-29 · **Amends:** what reaches the disk while a take is made in [ADR 28](0028-a-recording-is-never-lost.md)

## Context

screenyap handed each second of the video to the system, which keeps what was written in memory for a while before the disk gets it.
A killed screenyap loses nothing by that, but a power cut or a crash of the machine does.
In a virtual machine whose power was cut, a take of 20 seconds was gone, and one of 125 seconds lost its last 34 ([#168](https://github.com/romnn/screenyap/issues/168)).

## Decision

- While a take is made, screenyap asks the disk to write out the video a second after it last did, and once more when the capture has ended.
  The first time, it asks the same for the names of the video and its folder.
- This runs beside the capture, which does not wait for it, since a busy disk can take many seconds for one sync.
- A take whose video the disk failed to write is partial.

## Consequences

A power cut loses up to about the last two seconds of a take: the fragment that was being written, and what came after the last sync.
On a busy disk it loses as much as the disk is behind.
A take is finished only when the disk has its whole video, which a busy disk delays.
