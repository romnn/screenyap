# 6. Capture with the ScreenCast portal and GStreamer on Linux and ScreenCaptureKit on macOS

**Status:** accepted, its Linux encoding amended by [ADR 20](0020-linux-encodes-at-constant-quality-without-a-rate-cap.md); amended by [ADR 14](0014-x11-sessions-record-the-pointers-monitor-and-need-a-compositing-manager.md), which picks the X11 monitor, and by [ADR 45](0045-x11-frames-are-shrunk-by-the-x-server-before-they-are-copied.md), which replaces `ximagesrc` · **Date:** 2026-12-04

## Context

The capture must include the overlay, record the microphone in sync with the screen, keep up with a 5K monitor, and produce a video any tool can open.
Agents look for transition glitches and layout shifts in the video, so frame rate matters more than full resolution.

## Decision

- **Linux under Wayland:** the xdg-desktop-portal ScreenCast interface with a monitor source and an embedded cursor, opened through the portal's PipeWire remote file descriptor into GStreamer's `pipewiresrc`.
  The portal's restore token is stored and replaced after each use, so the monitor dialog appears only on the first recording.
  The portal session stays open until the video file is finalized.
- **Linux under X11:** GStreamer's `ximagesrc`.
- **Linux encoding:** the microphone comes from `pulsesrc`, the default source of PipeWire's Pulse server.
  Video is scaled to at most 2560 pixels on the long edge, encoded with `x264enc` at 60 frames per second with a keyframe every second, and muxed with AAC audio into MP4.
- **macOS 15 and later:** ScreenCaptureKit with a display filter that includes the overlay, `sourceRect` for window crops, `captureMicrophone`, and `SCRecordingOutput` writing the MP4.
  A second stream output delivers frames for the still images.

On both platforms, still images come from the captured frames before encoding, so they are lossless.

## Consequences

The Linux binary links the system's GStreamer and needs its PipeWire and x264 plugins.
On first use under Wayland the desktop asks which monitor to share.
A crash before the file is finalized loses the recording; durability beyond that is out of scope.
Revisit the frame rate if `x264enc` cannot sustain 60 frames per second at 2560 pixels on typical hardware.

## References

- [ScreenCast portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html)
- [ScreenCaptureKit recording and microphone capture](https://developer.apple.com/videos/play/wwdc2024/10088/)
