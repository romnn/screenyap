# 48. An X11 picture is looked at again before it is recorded

**Status:** accepted · **Date:** 2026-12-23 · **Amends:** when and how the screen is read in [ADR 45](0045-x11-frames-are-shrunk-by-the-x-server-before-they-are-copied.md)

## Context

On NVIDIA, recordings flashed a completely different picture for a frame or two ([#99](https://github.com/romnn/screenyap/issues/99)).
It is the desktop half painted: the compositing manager paints from the lowest window up on the GPU, and a read of the screen does not wait for it.
Such reads come right after the X server reports a repaint, for two milliseconds on an idle machine and for eight and more on a busy one, so no fixed wait rules them out.

## Decision

- The screen is read once per repaint, which the X server reports through the Damage extension, three tenths of the way to the next one.
  While nothing repaints it is read at the video's rate.
- A finished screen does not change between two repaints.
  So 32 lines of each picture are compared with the same lines of the screen at six tenths, and a picture that differs is left out: the video shows the one before for a frame longer.
  After five in a row the next is taken as it is, so the video goes on whatever the screen does.
- The X server's own time of a repaint counts, since its report can wait while a picture is copied out.

## Consequences

Recording a 6144×3456 desktop on a machine with five times more load than CPUs, 5 of 4500 pictures were wrong, against 102 of 2700 before, and the video was as smooth.
The second look costs the X server about 1 ms a picture.
On that machine about a fifth of the pictures are left out, so motion is a little less even than the desktop's.
A window lower than a thirtieth of the screen can lie between the lines and be missed.
A stall of the GPU that lasts through both looks still lets a wrong picture through.
