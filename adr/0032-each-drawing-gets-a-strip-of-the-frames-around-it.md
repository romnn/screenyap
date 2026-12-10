# 32. Each drawing gets a strip of the frames around it

**Status:** accepted; amended by [ADR 34](0034-a-moment-is-framed-around-its-drawing.md), which frames the strip around its drawing before and after it; the image format amended by [ADR 41](0041-frames-are-jpeg-except-the-crops.md), which saves the strip as JPEG · **Date:** 2026-12-08 · **Amends:** the frames in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)

## Context

A drawing's moment has one still, but much design feedback is about motion: a layout shift when a page opens, a flicker when a tab changes, a gauge that jumps ([#44](https://github.com/romnn/screenyap/issues/44)).
Agents read images but not video, so a reader had to guess times and extract frames with ffmpeg to see what the speaker pointed at.

## Decision

Each drawing also gets a frame strip: one PNG in `frames/`, named after the moment's time with `-strip`, holding up to eight small frames from a second before the drawing started to a second after it ended, four to a row.
Each frame's long edge is at most 320 pixels, so a strip of eight is about half a megapixel.
The strip stays between the hide cuts around its drawing, so it never joins two sides of a cut.

The frames are read back from the finished `recording.mp4` while the transcript is made, not kept from the live capture.
The saved video holds exactly the frames that reached the disk, at their times, however long the drawing; a live ring of frames would drop frames under load, when the capture's frame channel coalesces them, and lose the frames before a long drawing.
Reading them back costs nothing while recording, and about one and a half seconds per drawing after it, alongside the transcription.
On Linux GStreamer decodes the video, through the `qtdemux`, `avdec_h264` and `videoconvert` elements the installation instructions already list; on macOS `AVAssetImageGenerator` does.

The moment carries `strip_url` and `strip_at_ms`, the time of each frame in order, next to the still's `frame_url` and `frame_at_ms`.
A drawing whose strip cannot be read or written has none, and the document's gaps count those drawings.

## Consequences

A reader sees the motion around a drawing without decoding the video.
Eight frames over two seconds are about a quarter of a second apart, so a flicker shorter than that can fall between them; the video still holds every frame.
`screenyap recover` makes no strips, since it knows no drawings.
