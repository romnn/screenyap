# 12. Window recordings record the focused window where the desktop names it, and a dragged area otherwise

**Status:** accepted; amended by [ADR 14](0014-x11-sessions-record-the-pointers-monitor-and-need-a-compositing-manager.md), under which X11 sessions name the focused window, and by [ADR 52](0052-a-screen-recording-under-wayland-shows-the-monitor-in-use.md), under which each monitor keeps its own share, and by [ADR 59](0059-a-click-does-not-cancel-choosing-the-area.md), under which a click does not cancel a selection · **Date:** 2026-12-04 · **Supersedes:** [ADR 5](0005-record-windows-by-cropping-the-monitor-capture.md) · **Amends:** item 7 of [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md), [ADR 2](0002-draw-only-while-a-key-chord-is-held.md)

## Context

[ADR 5](0005-record-windows-by-cropping-the-monitor-capture.md) cropped the monitor capture to the focused window's frame, which it took from the GNOME Shell extension on GNOME.
The extension is now optional ([ADR 11](0011-linux-draws-through-one-x11-overlay.md)), and without it no Wayland client can learn which window has focus or where it is; X11's `_NET_ACTIVE_WINDOW` sees only X windows under XWayland.
The reason to crop the monitor capture rather than record a window stream still holds: a window stream would not contain the drawings.

## Decision

Every recording captures the whole monitor, overlay included, and a window recording crops it to one rectangle for the whole take.
On the window chord, screenyap takes the focused window's frame where the desktop names it: through the GNOME Shell extension when GNOME Shell runs it, and from the frontmost window on macOS.
Anywhere else, the screen dims and the user drags out the area to record; a right-click, or a click without a drag, cancels.
The crop is computed in the capture's pixels from the overlay's coordinates, and the same mapping places every drawing's bounding box.

## Consequences

Window recordings work on every Linux desktop, at the cost of one drag where the desktop keeps the focused window to itself.
The area does not follow a window that moves, and anything covering it is recorded.
A recording covers one monitor: an area on another monitor than the one shared last time makes the portal ask again which monitor to share, and an area across two monitors is cut to the shared one.
The AREC document names the window where its title is known, and otherwise describes an area the speaker chose.

## References

- [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md) for the capture stacks.
