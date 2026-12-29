# 52. A screen recording under Wayland shows the monitor in use

**Status:** accepted; the monitor on KDE Plasma, Sway and Hyprland amended by [ADR 57](0057-the-layer-shell-says-which-monitor-is-in-use.md), and how a token is found by [ADR 63](0063-a-shared-monitor-is-found-again-wherever-it-is.md) · **Date:** 2026-12-25 · **Amends:** the monitor a Wayland recording shares in [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md)

## Context

The portal hands out a restore token with each shared monitor, which shares that monitor again without a dialog, and screenyap kept only the last one.
A screen recording therefore showed the monitor shared last, whichever one the user worked on, and a drawing on another monitor was dropped without a word ([#118](https://github.com/romnn/screenyap/issues/118)).
X11 sessions and macOS record the monitor under the pointer.
Only GNOME Shell with the extension can say under Wayland where the pointer is.

With the extension and no focused window, the window key did nothing, since the user drags an area out on the X11 overlay, in the X screen's pixels, while the extension draws in the compositor's logical coordinates ([#126](https://github.com/romnn/screenyap/issues/126)).

## Decision

- The rule for which monitor a take records is the same everywhere: the one that holds the most of the requested area, or for the whole screen the one the pointer is on.
  With the extension, its monitors and its pointer decide, which it reports from protocol 6 on.
  Without it nobody says where the pointer is, and a screen recording shows the monitor shared last, as before.
- screenyap keeps one restore token for each monitor, with the monitor's place in the desktop, and uses the one of the monitor it wants.
  Sharing a monitor forgets every other one that overlaps it, whose place is from before the monitors were rearranged.
- A token can still share another monitor than the one it was saved for. screenyap then gives that monitor back, and the portal asks.
- An area to record says whether it is in logical coordinates or in the X screen's pixels.
  Once the portal has shared its monitor, whose place is known in both, an area dragged out on the X screen is translated for the extension, which draws that take too.
- The first drawing of a take that lies outside the recording is announced with a notification.

## Consequences

Each monitor shows the portal's dialog once, and once more after an update from a version that kept a single token.
The portal does not say whether it showed its dialog, so when it no longer honours a token and the user picks another monitor than the one in use, it asks a second time.
On KDE Plasma, Sway and Hyprland a screen recording still shows the monitor shared last, and a drawing elsewhere is announced.
