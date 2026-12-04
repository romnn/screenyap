# 16. The macOS overlay draws ink as Core Animation shape layers

**Status:** accepted · **Date:** 2026-12-04 · **Amends:** the overlay's painting in [ADR 15](0015-macos-routes-the-pointer-in-an-event-tap-and-writes-with-avassetwriter.md)

## Context

ADR 15 has the macOS panel paint the ink with the `tiny-skia` renderer the X11 overlay uses.
That renderer fills a bitmap the size of the display, and a pointer move changes the ink, so each move would upload a new image: a 5K Retina display is about 59 MB of pixels.
The X11 overlay needs a bitmap because X has no vector drawing for it to use; Core Animation draws and composites paths itself.

## Decision

- Each stroke is two `CAShapeLayer`s on a layer of the panel's own: its translucent black halo, then its ink, both stroking the stroke's shared outline with round caps and joins, in the shared ink style.
  A pointer move only replaces the two layers' path.
- The shared `drawing::stroke` keeps the geometry both overlays use: the outline, the reach of the eraser, what counts as an accidental drawing, and what a finished drawing reports.
  Painting into a bitmap moves into the X11 overlay, the only one that uses it.

## Consequences

Ink on macOS looks like ink on Linux, but antialiasing comes from Core Animation and may differ by a pixel at the edges.
`tiny-skia` is a Linux-only dependency.
