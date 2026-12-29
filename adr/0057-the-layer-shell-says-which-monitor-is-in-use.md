# 57. The layer shell says which monitor is in use

**Status:** accepted; what is asked for with one monitor amended by [ADR 63](0063-a-shared-monitor-is-found-again-wherever-it-is.md) · **Date:** 2026-12-28 · **Amends:** the monitor a recording shows on KDE Plasma, Sway and Hyprland in [ADR 52](0052-a-screen-recording-under-wayland-shows-the-monitor-in-use.md)

## Context

On these desktops a screen recording showed the monitor shared last, since a Wayland client cannot ask where the pointer is ([#150](https://github.com/romnn/screenyap/issues/150)).
The layer shell lets the compositor choose the monitor of a surface, "generally \[...\] the one that the user most recently interacted with", and `wl_surface.enter` then names it.

In headless sessions of Sway 1.12, Hyprland 0.57 and KWin 6 with two monitors the surface came up on the one the pointer had moved to, and in Sway and Hyprland also on the one that got the keyboard focus.

## Decision

- Before a screen recording with several monitors, the overlay shows an empty surface without naming a monitor, and screenyap asks the portal for the monitor it comes up on.
- With one monitor, or when the compositor does not say within half a second, it asks for the monitor shared last, as before.
- What the portal then shares is what the recording shows.

A surface on every monitor that takes the pointer for a moment would tell where the pointer is, but the app below would lose it, and with it the menu or the hovered button that the recording is about.

## Consequences

What counts as in use is the compositor's decision, so with the keyboard focus on another monitor than the pointer it can differ from X11 and macOS, where the pointer decides.
As on GNOME, the desktop may ask once for each monitor to be shared, and again after the monitors were rearranged.
