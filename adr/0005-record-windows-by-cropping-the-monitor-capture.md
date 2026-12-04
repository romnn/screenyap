# 5. Window recordings crop the monitor capture to the focused window's frame

**Status:** superseded by [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md) · **Date:** 2026-12-04

## Context

A window capture (a portal window stream, or a ScreenCaptureKit window filter) contains that window's pixels only, so the overlay's drawings would be missing from the video.
Selecting a window by clicking or dragging needs its own selection UI.

## Decision

Every recording captures the whole monitor, overlay included.
For a window recording, the daemon takes the focused window's frame when the recording starts and crops the capture to it for the whole take.
The focused window comes from the GNOME Shell extension, from `_NET_ACTIVE_WINDOW` on X11, and from the frontmost window on macOS.

The crop is computed in the capture's pixels, after mapping from the overlay's logical coordinates through the monitor's origin and scale, and the same mapping places every drawing's bounding box.

## Consequences

The crop does not follow a window that moves, and anything covering the window, such as a notification, is recorded.
For walking through a UI that stays in place this is acceptable.

## References

- [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md) for the capture stacks.
