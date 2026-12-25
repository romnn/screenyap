# 43. The pen strokes of one gesture are one moment

**Status:** accepted; amended by [ADR 51](0051-removing-ink-ends-a-pen-gesture.md), which ends a gesture when ink is removed; the stills amended by [ADR 56](0056-the-frame-a-drawing-ends-on-can-be-its-still.md), where no later frame shows a drawing · **Date:** 2026-12-11 · **Amends:** the key moments in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md), one per finished drawing

## Context

Each pen stroke was a moment of its own, with its own still, crop, strip and caption.
An icon, an arrow or a few lines sketching a layout take several strokes, so one gesture became 7 to 11 near-identical moments, each caption quoting a fragment of one sentence, some saying nothing was said ([#82](https://github.com/romnn/screenyap/issues/82)).
An agent reads them as separate points.

## Decision

A pen stroke joins the drawing before it when that drawing is a pen drawing, the stroke starts within 1.5 s of its last stroke's end with no hide cut in between, and the stroke's box touches the drawing's box grown on every side by its larger side.
Boxes count only the part the video shows, so ink beyond a recorded window does not widen a drawing's reach.
The drawing then spans its strokes: its box is their union, it starts with the first and ends with the last, and its caption quotes what was said across all of them.
A rectangle frames one target on purpose, so it never joins a drawing and none joins it.

Grouping happens as the strokes arrive, since a drawing's still is the first live frame after its last stroke that shows it, and a frame shows it only when it shows each of its strokes, its last one always.
The search for that frame only finds it.
Closing the drawing, when a drawing arrives that does not join it or the take stops, or at once for a rectangle, hands that search to the writer, so a search that a joining stroke replaced has nothing to write with, and no still of a part of a gesture is left in the folder.

The moment says how many strokes it took, in its caption and heading; the moment's JSON fields stay as they were.

## Consequences

On the three takes of #82, the gestures there become 2, 3 and 1 moments instead of 11, 8 and 7, and the takes 30, 58 and 29 moments instead of 48, 75 and 43.
Growing the box by half its larger side instead split the eye of one take back into strokes.
Two separate points made with quick, close pen strokes become one moment; its strip and caption cover both.
A found frame waits in memory, one at most, until its pen drawing can no longer grow; a crash loses it with the other drawings, as [ADR 28](0028-a-recording-is-never-lost.md) allows, since the video keeps the ink.
