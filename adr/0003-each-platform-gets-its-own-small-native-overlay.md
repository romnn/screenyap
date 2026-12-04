# 3. Each platform gets its own small native overlay, and the overlay owns the ink

**Status:** superseded on Linux by [ADR 11](0011-linux-draws-through-one-x11-overlay.md); accepted for macOS · **Date:** 2026-12-04

## Context

The overlay must stay above every window, let input through while no drawing chord is held, take the pointer the moment one is pressed, and appear in the screen capture.
The hard case is the handoff: a user presses the pen chord and clicks at once, often without moving the mouse first.

GNOME does not implement `wlr-layer-shell`, and a regular Wayland window can be neither kept on top nor made click-through there.
A spike on GNOME Shell 50.1 showed that an XWayland override-redirect window stays on top, passes clicks through with an empty X input shape, and is captured by Mutter's screencast.
It also showed the failure that rules it out: after the input shape is filled, the next click without pointer motion still reaches the app underneath, because Mutter picks the pointer's surface again only on motion.

Webview stacks (Tauri) and GPUI were considered.
Neither can keep a window on top or click-through on GNOME, and both add a large dependency to what is a surface that draws paths.

## Decision

Each platform has one native overlay:

- **GNOME (Wayland):** a GNOME Shell extension, embedded in the binary and installed by it.
  The ink is a Clutter actor inside the compositor; a chord press grabs the stage, so the very next click is the overlay's, with no race.
  The extension also reports the focused window's frame and the monitor scale for window recordings.
- **X11:** an override-redirect window with a 32-bit ARGB visual whose X Shape input region is empty until a chord is held.
- **macOS:** a non-activating borderless `NSPanel` above other windows, which ignores mouse events until a chord is held.

Other Wayland compositors (KDE Plasma, Sway, Hyprland) are not supported yet; a `wlr-layer-shell` overlay is the planned way to add them.

The overlay owns the ink: it records strokes, erases and clears them, and reports each finished drawing with its tool, start and end times, bounding box and a few sample points.
The daemon owns the recording and everything written to the folder.
The Rust overlays share one ink module that renders with `tiny-skia`; the GNOME extension implements the same behavior in GJS with Cairo.

The ink is a saturated pink-red (`#FF2D55`) with round caps and a thin dark halo, so it reads on both light and dark UIs.

## Consequences

Ink behavior exists twice, in Rust and in GJS; the end-to-end tests of [ADR 10](0010-ci-records-real-drawings-end-to-end-on-every-platform.md) hold the two to the same behavior.
On GNOME the extension must be installed once, and GNOME on Wayland loads a new extension only after logging out and back in.
The extension has to follow GNOME Shell's yearly API changes.

## References

- [Mutter 50.1 stacking](https://gitlab.gnome.org/GNOME/mutter/-/blob/50.1/src/core/stack-tracker.c), [X11 input shape](https://gitlab.gnome.org/GNOME/mutter/-/blob/50.1/src/x11/window-x11.c)
- [wayscriber's GNOME notes](https://github.com/devmobasa/wayscriber), which document the same limits.
