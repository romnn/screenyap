# 34. A moment is framed around its drawing

**Status:** accepted · **Date:** 2026-12-09 · **Amends:** [ADR 32](0032-each-drawing-gets-a-strip-of-the-frames-around-it.md) and the frames in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)

## Context

A moment's still is the whole screen, and its strip shrank the whole screen to 320 pixels a frame ([#63](https://github.com/romnn/screenyap/issues/63)).
At that size no text on a 2560-pixel screen is legible, so a strip could not show what changed, and most of its frames showed the drawing being dragged.
A whole frame can also hold earlier drawings still on screen and red boxes the page draws itself, so a reader had to work out `bbox` in pixels to tell which box the speaker drew.

## Decision

Each moment's region is its drawing's bounds with half their size added on each side, at least 240 pixels on a side, moved inside the frame.

- Beside its still, each moment gets the still's region at full resolution, `<time>-<number>-crop.png` named after the drawing's time and its place in the take, which no two drawings share, as the strip now is too, cut from the same captured frame, and named in the moment as `crop_url`.
  The whole frame stays, for context, and stands in where the crop cannot be written.
- The strip shows the same region, up to four frames from the second before the drawing started and up to four from the second after it was finished, none from while it was drawn, each at most 480 pixels on its long edge, so a region around a drawing usually keeps the video's own resolution.
  It stays between the hide cuts around the drawing and within the video, so a drawing near a cut or the end has fewer frames, and each half keeps only frames from its own side of the drawing.

The platforms' frame readers hand each decoded frame to the strip, which crops and scales it, so a reader never holds several whole frames.

## Consequences

The document points a reader at the crop first.
A strip is legible and shows the change before and after a drawing, at the cost of the screen outside the region and the drawing's own motion, which the video keeps.
A strip of eight square regions is at most about 1.8 megapixels instead of half a megapixel.
