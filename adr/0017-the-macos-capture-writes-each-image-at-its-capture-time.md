# 17. The macOS capture writes each image at its capture time, on the host clock

**Status:** accepted · **Date:** 2026-12-04 · **Amends:** the video timing in [ADR 15](0015-macos-routes-the-pointer-in-an-event-tap-and-writes-with-avassetwriter.md)

## Context

ADR 15 writes each frame ScreenCaptureKit sends, and repeats the last one at each 60 fps tick the screen sends none.
With two paths choosing times, a tick could write at 116 ms just before a late callback delivered a frame stamped 108 ms, and the writer needs rising times on each track.
Writing only at fixed 60 fps slots instead, with one image waiting for its slot, keeps times rising but starves a screen that changes faster than the slots: each newer image replaces the one a slot could have used.
Drawings are burned into the video, and a still is picked from the frames after a drawing ends, so no frame may show something before its own time.

## Decision

- **One append path.** Each complete screen image is written when it arrives, at its capture time rounded up to the millisecond, or one millisecond after the previous frame when that is later; the file's video timescale is milliseconds, so frames written apart stay apart.
- **Repeats only when idle.** A timer on the capture queue writes the last image again, at the current millisecond, once a frame interval has passed without a frame, so the video covers the whole take.
- **Backpressure.** While the writer is busy, the newest image waits, replacing an older waiting one, and the next tick or image writes it.
- **One clock.** The writer gets host-clock times, which drawings use; a stream whose synchronization clock is not the host clock ends the capture with an error rather than drifting.
- **Time zero** is the first microphone sample after the first complete image, which becomes the first frame; the capture has started once the writer took audio and video.
- **The end.** A stop writes the last image a frame before the stop time, and the writer's session ends a frame after the last frame, so the file covers the take.
- Each image is copied out of its surface at once; stills share the copy, and only the last and the waiting image hold surfaces.

## Consequences

A late frame appears a little late, never early, and the video's frame rate varies up to 60 frames a second.
A writer that stays busy drops intermediate images but never stalls.
If a Mac's stream runs on another clock, recordings fail with a clear error until screenyap converts audio times between clocks.
