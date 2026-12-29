# 56. The frame a drawing ends on can be its still

**Status:** accepted; amended by [ADR 64](0064-a-still-shows-a-drawing-to-its-end.md) for the frames after a drawing's end · **Date:** 2026-12-25 · **Amends:** which frames show a drawing in [ADR 23](0023-a-key-hides-everything-screenyap-draws.md) and [ADR 43](0043-the-pen-strokes-of-one-gesture-are-one-moment.md)

## Context

A drawing's still is the first live frame after its end that shows it.
Stopping the recording or hiding the drawings ends a drawing in progress, and no later frame shows it: the first cuts the video there, and the second takes the ink away.
Such a drawing was left without a still, and one ended by a stop was left out of the recording altogether, since its end lay after the cut ([#139](https://github.com/romnn/screenyap/issues/139)).

## Decision

- A drawing in progress when the recording stops ends where the video ends.
- When no later frame shows a drawing, the last frame from before its end does, if the ink is on it.
  A frame shows until the next one comes, so that frame is what the screen showed at the end.

## Consequences

The still of such a drawing can lack the ink of its last few milliseconds.
A frame from before the end is never preferred to one after it.
