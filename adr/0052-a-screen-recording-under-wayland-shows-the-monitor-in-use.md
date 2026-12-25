# 52. A screen recording under Wayland shows the monitor in use

**Status:** accepted · **Date:** 2026-12-25 · **Amends:** the monitor a Wayland recording shares in [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md), and who draws a take in [ADR 24](0024-a-take-uses-any-gnome-extension-that-can-draw-it.md)

## Context

The portal hands out a restore token with each shared monitor, which shares that monitor again without a dialog, and screenyap kept only the last one.
A screen recording therefore showed the monitor shared last, whichever one the user worked on, and a drawing on another monitor was dropped without a word ([#118](https://github.com/romnn/screenyap/issues/118)).
X11 sessions and macOS record the monitor under the pointer.
Only GNOME Shell with the extension can say under Wayland where the pointer is.

With the extension and no focused window, the window key did nothing, since the user chooses an area on the X11 overlay, whose coordinates differ from the extension's ([#126](https://github.com/romnn/screenyap/issues/126)).

## Decision

- screenyap keeps one restore token for each monitor, with the monitor's place in the desktop, and uses the one whose monitor holds the most of what is to be recorded.
- With the extension, a screen recording records the monitor the pointer is on when it starts; the extension names it from protocol 6 on. Elsewhere it shows the monitor shared last, as before.
- A token can share another monitor than it was saved for, after the monitors were rearranged. A monitor that does not hold what is to be recorded is given back, and the portal asks.
- Whatever the user picks in the portal's dialog for the whole screen is right, also when the pointer is elsewhere.
- Whoever the user drags an area out on also draws the take: with the extension and no focused window, the X11 overlay draws that take.
- The first drawing of a take that lies outside the recording is announced with a notification.

## Consequences

Each monitor shows the portal's dialog once, and once more after an update from a version that kept a single token.
A take of a dragged area on GNOME has no icon in the top bar, which only the extension draws.
On KDE Plasma, Sway and Hyprland a screen recording still shows the monitor shared last, and a drawing elsewhere is announced.
