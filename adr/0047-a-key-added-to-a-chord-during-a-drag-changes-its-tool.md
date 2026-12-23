# 47. A key added to a chord during a drag changes its tool

**Status:** accepted · **Date:** 2026-12-23 · **Amends:** which drawing a drag makes in [ADR 2](0002-draw-only-while-a-key-chord-is-held.md)

## Context

The tools' chords share keys: Ctrl is the pen, and Ctrl+Shift the rectangle.
A user who presses Ctrl and the mouse button, and Shift a moment later, means a rectangle.
Any change of the chord finished the drawing, so a dot stayed and the rest of the drag drew nothing ([#98](https://github.com/romnn/screenyap/issues/98)).

## Decision

- A key added during a drag that completes another tool's chord makes the drag that tool's, as if it had been from its press: a stroke becomes the rectangle from its start, and an eraser takes the stroke away.
- Letting go of a key still finishes the drawing as it is.
  The keys rarely come up together, so a rectangle whose Shift goes first must not turn into a stroke.
- This follows from the chords, not from the tools, so it holds for any configuration.

## Consequences

A pen stroke during which the user adds Shift loses its path to the rectangle.
