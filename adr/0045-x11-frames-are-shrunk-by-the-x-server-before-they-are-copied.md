# 45. X11 frames are shrunk by the X server before they are copied

**Status:** accepted; amended by [ADR 66](0066-while-recording-on-nvidia-the-screen-holds-only-finished-pictures.md), which changes what the screen holds on NVIDIA, and by [ADR 67](0067-an-x11-picture-has-the-time-at-which-the-x-server-copied-the-screen.md), which changes a frame's time · **Date:** 2026-12-23 · **Amends:** the X11 capture in [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md) and [ADR 14](0014-x11-sessions-record-the-pointers-monitor-and-need-a-compositing-manager.md)

## Context

GStreamer's `ximagesrc` copies the whole screen at full size for every frame, and `videoscale` shrinks it on the CPU.
On a 6144×3456 screen with an NVIDIA GPU a frame took 26 to 30 ms, 18 ms of it in the X server, which also draws the desktop: the video reached half its frame rate, and the desktop fell to about 10 new pictures a second ([#97](https://github.com/romnn/screenyap/issues/97)).

## Decision

- In an X11 session screenyap reads the screen itself, on a thread with its own X connection, and pushes the frames into the pipeline through an `appsrc`.
- For each frame the X server copies the recorded area into a pixmap, shrinks it to the video's size with XRender, and copies the result into shared memory.
  The first copy is needed: on NVIDIA, a composite straight from the screen saw only every second picture the compositor showed.
  Shrinking to less than half goes through half size first, so thin strokes of text survive.
- The next picture is taken while the last one is copied out of shared memory, which on a busy machine takes longer than the X server needs.
- A frame's time is when the X server was asked for it, on the monotonic clock overlay events use, and a late frame moves the next ones instead of making them hurry.
- The pointer is drawn into the frame from the image and position the X server reports with it.

## Consequences

On that screen the X server takes about 4 ms a frame, the video shows about 57 new pictures a second, and the desktop keeps its frame rate.
The X server must offer XRender, XFixes and MIT-SHM 1.2, as Xorg and Xvfb do; without them a recording fails to start and says so.
Without a GPU the X server shrinks on the CPU, which a large screen can be too much for.
On NVIDIA a read of the screen now and then returns a stale picture, as it did with `ximagesrc`, and it flashes in the video ([#99](https://github.com/romnn/screenyap/issues/99)).
