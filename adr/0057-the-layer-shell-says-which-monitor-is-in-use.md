# 57. The layer shell says which monitor is in use

**Status:** accepted · **Date:** 2026-12-28 · **Amends:** the monitor a recording shows on KDE Plasma, Sway and Hyprland in [ADR 52](0052-a-screen-recording-under-wayland-shows-the-monitor-in-use.md)

## Context

On these desktops a screen recording showed the monitor shared last, since a Wayland client cannot ask where the pointer is ([#150](https://github.com/romnn/screenyap/issues/150)).
The layer shell lets the compositor choose the monitor of a surface, "generally \[...\] the one that the user most recently interacted with", and `wl_surface.enter` then names it.

In headless sessions of Sway 1.12, Hyprland 0.57 and KWin 6 with two monitors the surface came up on the one the pointer had moved to, and in Sway and Hyprland also on the one that got the keyboard focus.

## Decision

- Before a screen recording, the overlay shows an empty surface without naming a monitor, and the recording shows the monitor it comes up on.
- When the compositor does not say within half a second, the recording shows the monitor shared last, as before.

A surface on every monitor that takes the pointer for a moment would tell where the pointer is, but the app below would lose it, and with it the menu or the hovered button that the recording is about.

## Consequences

What counts as in use is the compositor's decision, so with the keyboard focus on another monitor than the pointer it can differ from X11 and macOS, where the pointer decides.
Each monitor asks once to be shared, as on GNOME.
