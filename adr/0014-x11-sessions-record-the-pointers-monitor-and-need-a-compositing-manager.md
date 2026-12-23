# 14. X11 sessions record the pointer's monitor, name the focused window, and need a compositing manager

**Status:** accepted; how the screen is read amended by [ADR 45](0045-x11-frames-are-shrunk-by-the-x-server-before-they-are-copied.md) · **Date:** 2026-12-04 · **Amends:** [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md), [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md)

## Context

[ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md) captures an X11 session with GStreamer's `ximagesrc`, which has no portal to ask which monitor to share.
The X11 overlay of [ADR 11](0011-linux-draws-through-one-x11-overlay.md) draws with transparent 32-bit windows; without a compositing manager to blend them, the X server shows their transparent pixels as black, over the whole screen.
Unlike XWayland, an X11 session's window manager tells every client which window has focus and where its frame is.

## Decision

- A session without `WAYLAND_DISPLAY` is an X11 session: the screen comes from `ximagesrc`, which reads only the area to record.
  A screen recording takes the monitor under the pointer; an area or window takes the monitor that holds most of it, cut to that monitor.
- A take ends, with its folder delivered, when the X screen stops being recordable as it was: when the monitor layout or the screen size changes, since `ximagesrc` would keep reading the old coordinates, and when the compositing manager stops, which also hides the overlay at once so its windows cannot black out the screen.
- Each take checks that a compositing manager owns `_NET_WM_CM_Sn` before it starts, and otherwise fails with a message that names one, such as picom.
  The check runs per take, since a compositing manager may start after the daemon at login.
- The window chord records the window the window manager names in `_NET_ACTIVE_WINDOW`, with its frame from `_NET_FRAME_EXTENTS` and its title from `_NET_WM_NAME`; when it names none, or a window that is gone or not on screen, the user drags out an area as under Wayland.
- The GNOME Shell extension is used only under Wayland, where it makes up for what Wayland keeps from X11 clients.

## Consequences

X11 sessions need no portal dialog, and window recordings there need no drag.
A desktop without a compositing manager, such as a bare tiling window manager, records only once one runs.
Plugging in or rearranging a monitor during a take ends it, even when the recorded monitor stays as it was.
Headless tests run Xvfb with picom; picom's damage tracking is off there, because over Xvfb it repaints from an outdated buffer and briefly hides parts of the ink.

## References

- [Extended Window Manager Hints](https://specifications.freedesktop.org/wm-spec/latest/), [ICCCM manager selections](https://x.org/releases/X11R7.6/doc/xorg-docs/specs/ICCCM/icccm.html#manager_selections)
