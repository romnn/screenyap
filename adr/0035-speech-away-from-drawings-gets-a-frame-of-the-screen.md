# 35. Speech away from drawings gets a frame of the screen

**Status:** accepted; the image format amended by [ADR 41](0041-frames-are-jpeg-except-the-crops.md), which saves the frame as JPEG; the free space it leaves amended by [ADR 53](0053-a-take-leaves-room-on-the-disk-for-its-document.md), under which everything a take writes leaves it · **Date:** 2026-12-09

## Context

Only drawings became moments with pictures ([#64](https://github.com/romnn/screenyap/issues/64)).
A speaker also talks about the screen without drawing: while scrolling, while an animation plays, or pointing with words such as "these things here".
A reader then had the words without the screen they referred to, and either guessed from the nearest drawing's frame, which can show another state of the page, or extracted frames from the whole video.

## Decision

Each transcript segment that no moment's pictures cover gets a frame of the screen at the segment's start, read back from the finished `recording.mp4` once the transcript is made.
A segment is covered when it overlaps the stretch from a moment's first picture to its last, its still and its strip as they were saved; a moment without pictures covers nothing.
The frame is `<start>-<line>-speech.png` in `frames/`, named after the line's place in the transcript, at most 1280 pixels on its long edge, so a page's headings and layout stay legible while a take with many remarks stays light, and the transcript line links it as `[screen]`.
Each frame is saved as it is read, so a long take never holds many in memory, and none is written that would leave less than 256 MB or 1024 files free on the disk, or where the disk cannot say, since `recording.arec` needs the room more.
`screenyap recover` makes these frames too, for every segment, since it knows no drawings.
A frame that cannot be read or written is left out and logged.

The document's Capture gaps also say that a drawing stays where it was drawn on the screen, so frames after a scroll show it around other content.

## Consequences

Every remark has a picture of the screen when it began, unless the disk is nearly full or the video cannot be read there.
A long remark during which the screen changes shows only its start; the video holds the rest.
