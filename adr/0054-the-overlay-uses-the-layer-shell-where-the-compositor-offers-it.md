# 54. The overlay uses the layer shell where the compositor offers it

**Status:** accepted · **Date:** 2026-12-25 · **Amends:** who draws under Wayland in [ADR 11](0011-linux-draws-through-one-x11-overlay.md)

## Context

[ADR 11](0011-linux-draws-through-one-x11-overlay.md) draws on every Wayland desktop but GNOME with the extension through XWayland.
An X11 window that no window manager manages has no defined role for a Wayland compositor, so each one guesses ([#129](https://github.com/romnn/screenyap/issues/129), measured with Sway 1.12 and Hyprland 0.57.2):

- Hyprland gives such a window every click, whatever its input region, so no click reached an app during a recording, and it blurs what lies behind it.
- Sway does not look for a new X11 window under a pointer at rest, so a drag right after the chord went to the app.
- Both take the clipboard from an X11 client only while an X11 window has the focus, so the folder's path did not reach it.

The layer shell (`zwlr_layer_shell_v1`) is the protocol for such overlays.
KDE Plasma, Sway, Hyprland and other compositors offer it, and GNOME does not.

## Decision

A Wayland session has one overlay, chosen when screenyap starts: the layer shell's where the compositor offers it, together with a data-control protocol for the clipboard, and otherwise the X11 overlay through XWayland with the optional extension, which is GNOME's case.

- Every monitor gets one surface above its windows and panels, for as long as a take or the choice of an area lasts.
  It has the monitor's own pixels, so ink is sharp at any scale, and works in the compositor's logical coordinates, as the portal does.
- The surface takes the pointer only while a tool is in use, through its input region.
  Compositors look for what is under the pointer again when a surface comes or goes, and not when an input region changes.
  Sway looks before a new surface has its content.
  An empty surface on the same monitor therefore comes after the change and goes with the next one.
- What the pen, the rectangle, the eraser and the pill do is one type, `Sketch`, which both overlays paint.
- `smithay-client-toolkit` and `wl-clipboard-rs` speak the protocols, in Rust alone, so the binary needs no other library of the system.

While the stream of the shared monitor starts, the overlay changes something invisible on every monitor 20 times a second.
Compositors send a new picture only when something changes, and the portal of Sway sends its first one before PipeWire has linked the recorder, which loses it.
On a still screen nothing else would change until the overlay shows, and that waits for the capture.

## Consequences

screenyap no longer needs XWayland on these desktops.
A click within a few milliseconds of pressing a chord still reaches the app, as in ADR 11.
Wayland still tells no other client which window has the focus or where the pointer is, so the window key lets the user drag out an area there, and a recording logs no clicks.
