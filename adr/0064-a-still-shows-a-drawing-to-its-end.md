# 64. A still shows a drawing to its end

**Status:** accepted · **Date:** 2026-12-29 · **Amends:** which frame is a drawing's still in [ADR 56](0056-the-frame-a-drawing-ends-on-can-be-its-still.md)

## Context

A drawing's still was the first live frame after its end with ink at 60 % of its last stroke.
The ink reaches the capture one to three frames after the mouse moved, so that frame often passed without the end of the stroke: of a line of 384 pixels drawn in 0.4 s, 26 to 66 were missing ([#174](https://github.com/romnn/screenyap/issues/174)).

## Decision

- The still is the first frame after the drawing's end that shows its last stroke to the end.
- The mouse often covers that end.
  When no frame shows it within 100 ms of the first that shows the drawing, the still is the earliest one where the least of the stroke is missing.
  Later frames could show the next page under the same ink.
- A drawing is looked for at 240 points along each stroke instead of 24, so that also on a long one a missing end is not taken for the part that the mouse covers.

## Consequences

The still shows the screen some frames later than before.
