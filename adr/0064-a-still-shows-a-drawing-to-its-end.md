# 64. A still shows a drawing to its end

**Status:** accepted · **Date:** 2026-12-29 · **Amends:** which frame is a drawing's still in [ADR 56](0056-the-frame-a-drawing-ends-on-can-be-its-still.md)

## Context

A drawing's still was the first live frame after its end with ink at 60 % of its last stroke.
The ink reaches the capture one to three frames after the mouse moved, so that frame often passed without the end of the stroke: of a line of 384 pixels drawn in 0.4 s, 26 to 66 were missing ([#174](https://github.com/romnn/screenyap/issues/174)).

## Decision

- The still is the first frame after the drawing's end that shows its last stroke to the end.
- When none does within 200 ms of the first frame that shows the drawing, the first of those that show the most of it is the still.
  The mouse can cover the end, and later frames may show the next page under the same ink.

## Consequences

The still shows the screen some frames later than before.
