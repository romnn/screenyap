# 55. Overlays paint at most once per shown picture

**Status:** accepted · **Date:** 2026-12-25 · **Amends:** how motions are gathered in [ADR 46](0046-the-x-server-gives-the-overlay-the-presses-made-with-a-tool-chord.md)

## Context

A mouse reports up to 1000 motions a second, a screen shows 60 to 240 pictures and the video holds 60.
Painting a long stroke costs about the same however much of it is new, so a painting for every motion costs the most just when the user draws fast, and on a busy machine it falls behind.
The Wayland overlay painted this way at first, and used 85 % of a processor core at 900 motions a second on a 1920×1080 screen.
It fell so far behind that it heard of a released chord before the press made with it, and lost the drawing.

## Decision

An overlay paints at most once for each picture the screen shows, and gathers the motions in between.

- Under the layer shell the compositor says when it has shown a picture, and only then does the next painting begin.
- The X server does not say that, so in X11 sessions a painting begins at least 8 ms after the one before.
- GNOME Shell repaints the extension's ink only when it draws its next picture.
- On macOS the ink is layers that Core Animation draws with each picture; what a fast mouse costs there is not measured.

Only the painting waits.
Every motion becomes part of its stroke, and a press, a release or a change of the tool takes effect at once, after the motions before it.

## Consequences

The same drag under the layer shell takes 15 % of a core.
In an X11 session of 2880×1620, 157 to 241 paintings a second become 110, and a pen stroke takes 13 % of a core instead of 25 %.
Ink follows the pointer up to one picture later than it could, or 8 ms in an X11 session.
